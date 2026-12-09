//! Native 5-step Yami-themed `egui` installation, hardware auto-configuration, and
//! 1-click legacy OBS Studio migration wizard (`SetupWizardApp`).
//!
//! Features a classic Windows Installer layout with a 192px obsidian branding sidebar,
//! custom vector ROBS emblem, crisp native OS typography (`Segoe UI` / `SFNS` / `DejaVuSans`),
//! non-blocking background thread installation with animated progress, and pure ASCII/vector
//! iconography so zero missing-glyph boxes ever appear.

use std::f32::consts::TAU;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame, Margin,
    Pos2, Rect, RichText, Sense, Stroke, TextStyle, Vec2,
};
use robs_core::UiLanguage;
use robs_migrate::{ObsInstallation, inspect_obs_dir};

use crate::i18n;
use crate::installer::{
    AUTOCONFIG_PROFILE_NAME, HardwareRecommendation, InstallOptions, InstallProgress,
    InstallReport, execute_install_with_progress, recommend_hardware_config,
};

/// Width of the classic left branding sidebar in logical pixels.
const SIDEBAR_WIDTH: f32 = 192.0;

/// Yami dark theme color palette matching ROBS Studio's desktop aesthetic.
pub mod yami {
    use egui::Color32;

    /// Deep obsidian left branding sidebar background (`#13141A`).
    pub const BG_SIDEBAR: Color32 = Color32::from_rgb(19, 20, 26);
    /// Primary window canvas background (`#1D1F26`).
    pub const BG_WINDOW: Color32 = Color32::from_rgb(29, 31, 38);
    /// Elevated panel and card background (`#272A34`).
    pub const BG_CARD: Color32 = Color32::from_rgb(39, 42, 52);
    /// Deep recessed input and log surface (`#16181E`).
    pub const BG_SURFACE: Color32 = Color32::from_rgb(22, 24, 30);
    /// Subtle structural border (`#3C404F`).
    pub const BORDER: Color32 = Color32::from_rgb(60, 64, 79);
    /// Primary Yami accent blue (`#3B68E8`).
    pub const ACCENT: Color32 = Color32::from_rgb(59, 104, 232);
    /// Deep Yami accent fill (`#284CB8`).
    pub const ACCENT_DARK: Color32 = Color32::from_rgb(40, 76, 184);
    /// Bright Yami accent highlight (`#6E93F5`).
    pub const ACCENT_LIGHT: Color32 = Color32::from_rgb(110, 147, 245);
    /// Positive / success status green (`#2EB872`).
    pub const SUCCESS: Color32 = Color32::from_rgb(46, 184, 114);
    /// Warning status amber (`#E5A530`).
    pub const WARNING: Color32 = Color32::from_rgb(229, 165, 48);
    /// Error status crimson (`#E05252`).
    pub const ERROR: Color32 = Color32::from_rgb(224, 82, 82);
    /// Primary high-contrast foreground text (`#EBEEF5`).
    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(235, 238, 245);
    /// Muted secondary label text (`#9DA3B4`).
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(157, 163, 180);
}

/// Attempts to read a crisp native OS UI font file from standard system font directories.
///
/// - Windows: `Segoe UI` (`%WINDIR%\Fonts\segoeui.ttf`, fallback `C:\Windows\Fonts\segoeui.ttf`)
/// - macOS: `SFNS` / `Helvetica`
/// - Linux: `DejaVuSans` / `LiberationSans` / `NotoSans`
fn load_native_ui_font_bytes() -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    let candidates: Vec<PathBuf> = {
        let win_dir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts_dir = win_dir.join("Fonts");
        vec![
            fonts_dir.join("segoeui.ttf"),
            PathBuf::from(r"C:\Windows\Fonts\segoeui.ttf"),
            fonts_dir.join("arial.ttf"),
        ]
    };

    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = vec![
        PathBuf::from("/System/Library/Fonts/SFNS.ttf"),
        PathBuf::from("/System/Library/Fonts/SFNSDisplay.ttf"),
        PathBuf::from("/System/Library/Fonts/Helvetica.ttc"),
        PathBuf::from("/Library/Fonts/Arial.ttf"),
    ];

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let candidates: Vec<PathBuf> = vec![
        PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        PathBuf::from("/usr/share/fonts/TTF/DejaVuSans.ttf"),
        PathBuf::from("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf"),
        PathBuf::from("/usr/share/fonts/noto/NotoSans-Regular.ttf"),
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
    }
    None
}

/// Attempts to read a native OS CJK fallback font file so Chinese/CJK glyphs render crisply.
fn load_native_cjk_font_bytes() -> Option<Vec<u8>> {
    #[cfg(target_os = "windows")]
    let candidates: Vec<PathBuf> = {
        let win_dir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts_dir = win_dir.join("Fonts");
        vec![
            fonts_dir.join("msyh.ttc"),
            PathBuf::from(r"C:\Windows\Fonts\msyh.ttc"),
            fonts_dir.join("msyh.ttf"),
            fonts_dir.join("Deng.ttf"),
            fonts_dir.join("simhei.ttf"),
            fonts_dir.join("simsun.ttc"),
            fonts_dir.join("NotoSansSC-VF.ttf"),
        ]
    };

    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = vec![
        PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
        PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
        PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"),
        PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"),
    ];

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let candidates: Vec<PathBuf> = vec![
        PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansSC-Regular.otf"),
        PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansSC-Regular.ttf"),
        PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc"),
        PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"),
        PathBuf::from("/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc"),
        PathBuf::from("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf"),
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
    }
    None
}

/// Applies the native ROBS Studio Installer theme, typography, and OS fonts to an [`egui::Context`].
///
/// Loads the host platform's native sans-serif UI font (`Segoe UI` on Windows, `SFNS`/`Helvetica`
/// on macOS, `DejaVuSans` on Linux) plus a native CJK fallback font, and configures crisp Yami dark
/// visuals and control spacing.
pub fn apply_setup_theme(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let has_native_ui = if let Some(bytes) = load_native_ui_font_bytes() {
        fonts.font_data.insert(
            "native_ui".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
            family.insert(0, "native_ui".to_owned());
        }
        true
    } else {
        false
    };
    if let Some(cjk_bytes) = load_native_cjk_font_bytes() {
        fonts.font_data.insert(
            "native_cjk".to_owned(),
            Arc::new(FontData::from_owned(cjk_bytes)),
        );
        if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
            let idx = usize::from(has_native_ui).min(family.len());
            family.insert(idx, "native_cjk".to_owned());
        }
        if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
            family.push("native_cjk".to_owned());
        }
    }
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = yami::BG_WINDOW;
    visuals.panel_fill = yami::BG_WINDOW;
    visuals.faint_bg_color = yami::BG_CARD;
    visuals.extreme_bg_color = yami::BG_SURFACE;
    visuals.override_text_color = Some(yami::TEXT_PRIMARY);
    visuals.selection.bg_fill = yami::ACCENT_DARK;
    visuals.selection.stroke = Stroke::new(1.0, yami::ACCENT);

    visuals.widgets.noninteractive.bg_fill = yami::BG_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = yami::BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, yami::BORDER);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(46, 50, 62);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(46, 50, 62);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, yami::BORDER);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(56, 61, 76);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(56, 61, 76);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, yami::ACCENT);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = yami::ACCENT_DARK;
    visuals.widgets.active.weak_bg_fill = yami::ACCENT_DARK;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, yami::ACCENT);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals(visuals);

    ctx.all_styles_mut(|style| {
        style
            .text_styles
            .insert(TextStyle::Small, FontId::new(11.5, FontFamily::Proportional));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::new(13.0, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(19.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        );
        style.spacing.button_padding = Vec2::new(12.0, 5.0);
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    });
}

/// Applies the ROBS Yami dark visual theme and native OS fonts to an [`egui::Context`].
///
/// Alias for [`apply_setup_theme`] retained for public API compatibility.
pub fn apply_yami_theme(ctx: &egui::Context) {
    apply_setup_theme(ctx);
}

/// Ordered stages of the 5-step ROBS setup wizard.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WizardStep {
    /// Step 1: Welcome banner, clean-room Rust/wgpu/egui highlights, and OBS detection status.
    Welcome,
    /// Step 2: Install directory selection, shortcut toggles, and uninstaller registration.
    InstallLocation,
    /// Step 3: Legacy OBS Studio profile & scene collection discovery and migration options.
    ObsMigration,
    /// Step 4: Live hardware auto-configuration recommendation preview and toggle.
    HardwareAutoConfig,
    /// Step 5: Background installation progress, migration report, and Finish / Launch page.
    InstallAndComplete,
}

impl WizardStep {
    /// All wizard steps in display order.
    pub const ALL: [Self; 5] = [
        Self::Welcome,
        Self::InstallLocation,
        Self::ObsMigration,
        Self::HardwareAutoConfig,
        Self::InstallAndComplete,
    ];

    /// Returns the zero-based step index (`0..=4`).
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Welcome => 0,
            Self::InstallLocation => 1,
            Self::ObsMigration => 2,
            Self::HardwareAutoConfig => 3,
            Self::InstallAndComplete => 4,
        }
    }

    /// Returns the concise label shown in the sidebar vertical step list.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::InstallLocation => "Install Location",
            Self::ObsMigration => "OBS Migration",
            Self::HardwareAutoConfig => "Auto-Config",
            Self::InstallAndComplete => "Finish",
        }
    }

    /// Returns the next wizard step, or `None` on the final step.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Welcome => Some(Self::InstallLocation),
            Self::InstallLocation => Some(Self::ObsMigration),
            Self::ObsMigration => Some(Self::HardwareAutoConfig),
            Self::HardwareAutoConfig => Some(Self::InstallAndComplete),
            Self::InstallAndComplete => None,
        }
    }

    /// Returns the previous wizard step, or `None` on the first step.
    #[must_use]
    pub const fn prev(self) -> Option<Self> {
        match self {
            Self::Welcome => None,
            Self::InstallLocation => Some(Self::Welcome),
            Self::ObsMigration => Some(Self::InstallLocation),
            Self::HardwareAutoConfig => Some(Self::ObsMigration),
            Self::InstallAndComplete => Some(Self::HardwareAutoConfig),
        }
    }
}

/// Active background installation worker state communicating over [`mpsc`] channels.
struct BackgroundInstallTask {
    /// Channel receiving real-time [`InstallProgress`] stage updates.
    progress_rx: Receiver<InstallProgress>,
    /// Channel receiving the final installation outcome once the worker finishes.
    result_rx: Receiver<Result<InstallReport, String>>,
    /// Timestamp when the background installation started.
    started_at: Instant,
    /// Latest target fraction reported by the worker thread (`0.0..=1.0`).
    target_fraction: f32,
    /// Smoothly interpolated fraction currently displayed in the progress bar.
    displayed_fraction: f32,
    /// Latest human-readable stage description displayed above the progress bar.
    status_text: String,
}

/// Interactive 5-step `egui` / `eframe` setup wizard for ROBS Studio.
pub struct SetupWizardApp {
    /// Currently displayed wizard step.
    step: WizardStep,
    /// Mutable installation options edited across steps 2-4.
    options: InstallOptions,
    /// Editable string backing the install directory text input.
    install_dir_input: String,
    /// Editable string backing the custom OBS Studio config directory text input.
    obs_dir_input: String,
    /// Inspected legacy OBS Studio installation, if present and valid.
    detected_obs: Option<ObsInstallation>,
    /// Error message when inspecting a user-supplied OBS directory failed.
    obs_inspect_error: Option<String>,
    /// Live hardware auto-configuration recommendation for this host.
    recommendation: HardwareRecommendation,
    /// Running background installation task while Step 5 is in progress.
    install_task: Option<BackgroundInstallTask>,
    /// Outcome of [`execute_install_with_progress`] once completed on Step 5.
    install_result: Option<Result<InstallReport, String>>,
    /// Whether clicking "Finish" should automatically launch ROBS Studio (checked by default).
    launch_on_finish: bool,
    /// Non-fatal error shown if launching ROBS Studio after installation fails.
    launch_error: Option<String>,
    /// Last UI language applied to the native window titlebar.
    last_title_language: UiLanguage,
}

impl SetupWizardApp {
    /// Creates a new [`SetupWizardApp`] initialized with `options` and live hardware &
    /// legacy OBS Studio inspection.
    #[must_use]
    pub fn new(options: InstallOptions) -> Self {
        let install_dir_input = options.install_dir.to_string_lossy().into_owned();
        let obs_dir_input = options
            .obs_config_dir
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let (detected_obs, obs_inspect_error) = match &options.obs_config_dir {
            Some(dir) => match inspect_obs_dir(dir) {
                Ok(install) => (Some(install), None),
                Err(err) => (None, Some(err.to_string())),
            },
            None => (None, None),
        };

        let recommendation = recommend_hardware_config();
        let launch_on_finish = !options.dry_run;
        let last_title_language = options.language;

        Self {
            step: WizardStep::Welcome,
            options,
            install_dir_input,
            obs_dir_input,
            detected_obs,
            obs_inspect_error,
            recommendation,
            install_task: None,
            install_result: None,
            launch_on_finish,
            launch_error: None,
            last_title_language,
        }
    }

    /// Returns the currently active wizard display [`UiLanguage`].
    #[must_use]
    pub const fn language(&self) -> UiLanguage {
        self.options.language
    }

    /// Updates the active wizard display [`UiLanguage`] (also persisted to fresh `global.toml`).
    pub fn set_language(&mut self, language: UiLanguage) {
        self.options.language = language;
    }

    /// Returns the currently active [`WizardStep`].
    #[must_use]
    pub const fn current_step(&self) -> WizardStep {
        self.step
    }

    /// Returns the current [`InstallOptions`].
    #[must_use]
    pub const fn options(&self) -> &InstallOptions {
        &self.options
    }

    /// Returns `true` while the background installation thread is actively executing.
    #[must_use]
    pub fn is_installing(&self) -> bool {
        self.install_task.is_some()
    }

    /// Returns the completed installation result, if installation has finished.
    #[must_use]
    pub const fn install_result(&self) -> Option<&Result<InstallReport, String>> {
        self.install_result.as_ref()
    }

    /// Polls the active background installation channels without blocking the UI thread.
    ///
    /// Returns `true` if the background task is still running and the UI should continue
    /// repainting smoothly.
    pub fn poll_install(&mut self) -> bool {
        let Some(task) = self.install_task.as_mut() else {
            return false;
        };

        while let Ok(update) = task.progress_rx.try_recv() {
            task.target_fraction = task.target_fraction.max(update.fraction);
            task.status_text = update.status;
        }

        // Smoothly advance the displayed bar so downloads and long steps feel fluid.
        let elapsed = task.started_at.elapsed().as_secs_f32();
        let creeping_floor = if task.target_fraction < 0.60 {
            let creep = 0.34 * (1.0 - (-elapsed / 6.0).exp());
            (task.target_fraction + creep).min(0.58)
        } else {
            task.target_fraction
        };
        let desired = task.target_fraction.max(creeping_floor);
        task.displayed_fraction += (desired - task.displayed_fraction) * 0.16;

        match task.result_rx.try_recv() {
            Ok(result) => {
                self.install_result = Some(result);
                self.install_task = None;
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                self.install_result = Some(Err(i18n::worker_disconnected_error(
                    self.options.language,
                )));
                self.install_task = None;
                false
            }
        }
    }

    /// Re-inspects the custom or auto-detected OBS Studio directory string.
    pub fn rescan_obs_directory(&mut self) {
        let trimmed = self.obs_dir_input.trim();
        if trimmed.is_empty() {
            self.options.obs_config_dir = None;
            self.detected_obs = None;
            self.obs_inspect_error = None;
            return;
        }

        let path = PathBuf::from(trimmed);
        self.options.obs_config_dir = Some(path.clone());
        match inspect_obs_dir(&path) {
            Ok(install) => {
                self.detected_obs = Some(install);
                self.obs_inspect_error = None;
            }
            Err(err) => {
                self.detected_obs = None;
                self.obs_inspect_error = Some(err.to_string());
            }
        }
    }

    /// Commits text inputs, transitions to [`WizardStep::InstallAndComplete`], and spawns
    /// the installation workflow on a background thread so the GUI stays 100% responsive.
    pub fn trigger_install(&mut self) {
        if self.install_task.is_some() {
            return;
        }

        let trimmed_install = self.install_dir_input.trim();
        if !trimmed_install.is_empty() {
            self.options.install_dir = PathBuf::from(trimmed_install);
        }
        if !self.obs_dir_input.trim().is_empty() {
            self.options.obs_config_dir = Some(PathBuf::from(self.obs_dir_input.trim()));
        } else {
            self.options.obs_config_dir = None;
        }

        self.step = WizardStep::InstallAndComplete;
        self.launch_error = None;
        self.install_result = None;
        self.launch_on_finish = !self.options.dry_run;

        let initial_status = if self.options.source_binary.is_none() && self.options.auto_download {
            "Downloading ROBS Studio from GitHub & installing...".to_owned()
        } else {
            "Preparing ROBS Studio installation...".to_owned()
        };

        let (progress_tx, progress_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let opts_clone = self.options.clone();

        std::thread::spawn(move || {
            let outcome = execute_install_with_progress(&opts_clone, |progress| {
                let _ = progress_tx.send(progress);
            });
            let _ = result_tx.send(outcome);
        });

        self.install_task = Some(BackgroundInstallTask {
            progress_rx,
            result_rx,
            started_at: Instant::now(),
            target_fraction: 0.08,
            displayed_fraction: 0.04,
            status_text: initial_status,
        });
    }

    /// Resolves the installed ROBS Studio executable path if present on disk.
    fn resolved_launch_binary(&self) -> Option<PathBuf> {
        self.install_result
            .as_ref()
            .and_then(|res| res.as_ref().ok())
            .and_then(|rep| rep.installed_binary.clone())
            .or_else(|| self.options.source_binary.clone())
            .filter(|p| p.is_file())
    }

    /// Attempts to spawn the installed ROBS Studio executable and closes the wizard on success.
    fn launch_robs(&mut self, ctx: &egui::Context) {
        let lang = self.options.language;
        let Some(bin_path) = self.resolved_launch_binary() else {
            self.launch_error = Some(i18n::launch_error_missing_binary(lang));
            return;
        };

        match Command::new(&bin_path).spawn() {
            Ok(_) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(err) => {
                self.launch_error = Some(i18n::launch_error_failed(lang, &bin_path, &err));
            }
        }
    }

    /// Renders the classic 192px deep obsidian left branding sidebar with custom vector
    /// ROBS gear+swirl emblem, title, version, vertical step indicator, and language toggle.
    fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        let lang = self.options.language;
        ui.vertical_centered(|ui| {
            ui.add_space(18.0);
            paint_robs_emblem(ui, 64.0);
            ui.add_space(10.0);
            ui.label(
                RichText::new("ROBS Studio")
                    .size(17.0)
                    .strong()
                    .color(yami::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(i18n::setup_version_label(lang, env!("CARGO_PKG_VERSION")))
                    .size(11.5)
                    .color(yami::TEXT_MUTED),
            );
        });

        ui.add_space(14.0);
        let sep_rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
        ui.painter().line_segment(
            [sep_rect.left_center(), sep_rect.right_center()],
            Stroke::new(1.0, Color32::from_rgb(38, 42, 54)),
        );
        ui.add_space(14.0);

        let current_idx = self.step.index();
        let finished_ok = matches!(self.install_result, Some(Ok(_)));

        for (idx, step) in WizardStep::ALL.iter().enumerate() {
            let is_completed = idx < current_idx || (idx == current_idx && finished_ok);
            let is_active = idx == current_idx && !finished_ok;

            let row_height = 36.0;
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), row_height), Sense::hover());
            let painter = ui.painter();

            if is_active {
                let highlight_rect = Rect::from_min_max(
                    Pos2::new(rect.left() - 6.0, rect.top() + 2.0),
                    Pos2::new(rect.right() + 6.0, rect.bottom() - 2.0),
                );
                painter.rect_filled(
                    highlight_rect,
                    CornerRadius::same(6),
                    Color32::from_rgb(28, 34, 52),
                );
            }

            let center = Pos2::new(rect.left() + 14.0, rect.center().y);
            let radius = 10.5;

            // Vertical connector line to the next step circle.
            if idx + 1 < WizardStep::ALL.len() {
                let line_color = if is_completed {
                    yami::SUCCESS
                } else {
                    Color32::from_rgb(46, 50, 64)
                };
                painter.line_segment(
                    [
                        Pos2::new(center.x, center.y + radius + 1.0),
                        Pos2::new(center.x, center.y + row_height - radius - 1.0),
                    ],
                    Stroke::new(1.5, line_color),
                );
            }

            if is_completed {
                painter.circle_filled(center, radius, yami::SUCCESS);
                paint_vector_checkmark(painter, center, 5.2, Color32::WHITE, 2.0);
            } else if is_active {
                painter.circle_filled(center, radius, yami::ACCENT);
                painter.circle_stroke(center, radius + 2.5, Stroke::new(1.2, yami::ACCENT_LIGHT));
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    format!("{}", idx + 1),
                    FontId::proportional(11.5),
                    Color32::WHITE,
                );
            } else {
                painter.circle_filled(center, radius, yami::BG_WINDOW);
                painter.circle_stroke(center, radius, Stroke::new(1.0, yami::BORDER));
                painter.text(
                    center,
                    Align2::CENTER_CENTER,
                    format!("{}", idx + 1),
                    FontId::proportional(11.5),
                    yami::TEXT_MUTED,
                );
            }

            let label_color = if is_active {
                yami::TEXT_PRIMARY
            } else if is_completed {
                Color32::from_rgb(206, 214, 230)
            } else {
                yami::TEXT_MUTED
            };

            painter.text(
                Pos2::new(center.x + 20.0, center.y),
                Align2::LEFT_CENTER,
                i18n::tr(lang, step.short_label()),
                FontId::proportional(if is_active { 13.0 } else { 12.5 }),
                label_color,
            );
        }

        ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
            ui.add_space(10.0);
            ui.label(
                RichText::new(i18n::tr(lang, "Pure Rust + wgpu"))
                    .size(11.0)
                    .color(Color32::from_rgb(104, 110, 128)),
            );
            ui.label(
                RichText::new(i18n::tr(lang, "Clean-Room Broadcast Suite"))
                    .size(10.5)
                    .color(Color32::from_rgb(88, 94, 112)),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let en_active = !lang.is_zh();
                let en_btn = egui::Button::new(
                    RichText::new(i18n::lang_en_label())
                        .size(11.5)
                        .color(if en_active {
                            yami::TEXT_PRIMARY
                        } else {
                            yami::TEXT_MUTED
                        }),
                )
                .fill(if en_active {
                    yami::ACCENT_DARK
                } else {
                    yami::BG_WINDOW
                })
                .stroke(Stroke::new(
                    1.0,
                    if en_active {
                        yami::ACCENT
                    } else {
                        yami::BORDER
                    },
                ));
                if ui.add_sized([74.0, 24.0], en_btn).clicked() {
                    self.options.language = UiLanguage::EnUs;
                }

                let zh_active = lang.is_zh();
                let zh_btn = egui::Button::new(
                    RichText::new(i18n::lang_zh_label())
                        .size(11.5)
                        .color(if zh_active {
                            yami::TEXT_PRIMARY
                        } else {
                            yami::TEXT_MUTED
                        }),
                )
                .fill(if zh_active {
                    yami::ACCENT_DARK
                } else {
                    yami::BG_WINDOW
                })
                .stroke(Stroke::new(
                    1.0,
                    if zh_active {
                        yami::ACCENT
                    } else {
                        yami::BORDER
                    },
                ));
                if ui.add_sized([74.0, 24.0], zh_btn).clicked() {
                    self.options.language = UiLanguage::ZhCn;
                }
            });
        });
    }

    /// Renders Step 1: Welcome screen and detected legacy OBS Studio banner.
    fn render_step_welcome(&self, ui: &mut egui::Ui) {
        let lang = self.options.language;
        ui.label(
            RichText::new(i18n::tr(lang, "Welcome to ROBS Studio Setup"))
                .size(20.0)
                .strong()
                .color(yami::TEXT_PRIMARY),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(i18n::tr(
                lang,
                "This wizard will install ROBS Studio on your computer, tune broadcast defaults \
                 for your hardware, and optionally migrate your existing OBS Studio workspace.",
            ))
            .color(yami::TEXT_MUTED),
        );
        ui.add_space(12.0);

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(i18n::tr(lang, "Included in this Installation"))
                    .strong()
                    .color(yami::TEXT_PRIMARY),
            );
            ui.add_space(6.0);
            highlight_row(
                ui,
                i18n::tr(lang, "Clean-Room Rust Core"),
                i18n::tr(
                    lang,
                    "Memory-safe scene graph, low-latency audio mixer, and atomic TOML/JSON storage.",
                ),
            );
            ui.add_space(4.0);
            highlight_row(
                ui,
                i18n::tr(lang, "wgpu Compositor & Native UI"),
                i18n::tr(
                    lang,
                    "Hardware-accelerated GPU rendering paired with a crisp Yami dark studio workspace.",
                ),
            );
            ui.add_space(4.0);
            highlight_row(
                ui,
                i18n::tr(lang, "1-Click Legacy OBS Migration"),
                i18n::tr(
                    lang,
                    "Non-destructively imports profiles, stream keys, and scene collections from OBS.",
                ),
            );
        });

        ui.add_space(12.0);

        if let Some(obs) = &self.detected_obs {
            banner_frame(Color32::from_rgb(24, 48, 39), yami::SUCCESS).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(i18n::tr(lang, "Legacy OBS Studio Installation Detected"))
                        .strong()
                        .color(yami::SUCCESS),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(i18n::obs_detected_counts(
                        lang,
                        obs.profiles.len(),
                        obs.collections.len(),
                        &obs.config_root,
                    ))
                    .size(12.5)
                    .color(yami::TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(i18n::tr(
                        lang,
                        "You can review and enable 1:1 non-destructive migration in Step 3.",
                    ))
                    .size(11.5)
                    .color(yami::TEXT_MUTED),
                );
            });
        } else {
            banner_frame(yami::BG_CARD, yami::BORDER).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(i18n::tr(lang, "Fresh ROBS Studio Installation"))
                        .strong()
                        .color(yami::TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(i18n::tr(
                        lang,
                        "No legacy OBS Studio configuration was auto-detected. ROBS will create a \
                         tuned workspace, or you can pick a custom OBS folder in Step 3.",
                    ))
                    .size(12.0)
                    .color(yami::TEXT_MUTED),
                );
            });
        }
    }

    /// Renders Step 2: Install Location & Shortcuts configuration.
    fn render_step_location(&mut self, ui: &mut egui::Ui) {
        let lang = self.options.language;
        ui.label(
            RichText::new(i18n::tr(lang, "Install Location & Shortcuts"))
                .size(19.0)
                .strong()
                .color(yami::TEXT_PRIMARY),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(i18n::tr(
                lang,
                "Choose where ROBS Studio and its system shortcuts should be installed.",
            ))
            .color(yami::TEXT_MUTED),
        );
        ui.add_space(10.0);

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(i18n::tr(lang, "Destination Folder")).strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let edit = egui::TextEdit::singleline(&mut self.install_dir_input)
                    .desired_width((ui.available_width() - 96.0).max(160.0));
                if ui.add(edit).changed() {
                    self.options.install_dir = PathBuf::from(self.install_dir_input.trim());
                }
                if ui.button(i18n::tr(lang, "Browse...")).clicked() {
                    let mut dialog = rfd::FileDialog::new()
                        .set_title(i18n::tr(lang, "Select ROBS Installation Directory"));
                    if self.options.install_dir.is_dir() {
                        dialog = dialog.set_directory(&self.options.install_dir);
                    }
                    if let Some(folder) = dialog.pick_folder() {
                        self.install_dir_input = folder.to_string_lossy().into_owned();
                        self.options.install_dir = folder;
                    }
                }
            });

            ui.add_space(8.0);
            ui.label(
                RichText::new(i18n::user_config_folder(lang, &self.options.robs_config_dir))
                    .size(12.0)
                    .color(yami::TEXT_MUTED),
            );

            ui.add_space(4.0);
            match &self.options.source_binary {
                Some(bin) if bin.is_file() => {
                    ui.label(
                        RichText::new(i18n::local_binary_ready(lang, bin))
                            .size(12.0)
                            .color(yami::SUCCESS),
                    );
                }
                _ => {
                    ui.checkbox(
                        &mut self.options.auto_download,
                        i18n::auto_download_checkbox(lang, &self.options.release_repo),
                    );
                    if self.options.auto_download {
                        ui.label(
                            RichText::new(i18n::auto_download_note(
                                lang,
                                &self.options.release_repo,
                            ))
                            .size(11.5)
                            .color(yami::SUCCESS),
                        );
                    } else {
                        ui.label(
                            RichText::new(i18n::tr(
                                lang,
                                "Auto-download disabled and no local robs binary found (only configuration and shortcuts will be set up).",
                            ))
                            .size(11.5)
                            .color(yami::WARNING),
                        );
                    }
                }
            }
        });

        ui.add_space(10.0);

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(i18n::tr(lang, "Desktop Integration")).strong());
            ui.add_space(6.0);
            ui.checkbox(
                &mut self.options.create_start_menu_shortcut,
                i18n::tr(lang, "Create Start Menu / Applications launcher shortcut"),
            );
            ui.checkbox(
                &mut self.options.create_desktop_shortcut,
                i18n::tr(lang, "Create Desktop shortcut for ROBS Studio"),
            );
            ui.checkbox(
                &mut self.options.register_uninstaller,
                i18n::tr(
                    lang,
                    "Install uninstaller and register in Windows Installed Apps",
                ),
            );
        });
    }

    /// Renders Step 3: Legacy OBS Studio Migration preview and folder selector.
    fn render_step_obs_migration(&mut self, ui: &mut egui::Ui) {
        let lang = self.options.language;
        ui.label(
            RichText::new(i18n::tr(lang, "Legacy OBS Studio Migration"))
                .size(19.0)
                .strong()
                .color(yami::TEXT_PRIMARY),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(i18n::tr(
                lang,
                "Import your existing OBS Studio settings, profiles, and scene collections 1:1. \
                 Your original OBS Studio folder is strictly read-only and is never modified.",
            ))
            .color(yami::TEXT_MUTED),
        );
        ui.add_space(10.0);

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.checkbox(
                &mut self.options.migrate_legacy_obs,
                RichText::new(i18n::tr(
                    lang,
                    "Enable 1:1 non-destructive migration from legacy OBS Studio",
                ))
                .strong(),
            );
            ui.add_enabled(
                self.options.migrate_legacy_obs,
                egui::Checkbox::new(
                    &mut self.options.overwrite_obs_migration,
                    i18n::tr(
                        lang,
                        "Overwrite previously migrated ROBS configs (re-import fresh from OBS)",
                    ),
                ),
            );
            ui.add_space(6.0);

            ui.add_enabled_ui(self.options.migrate_legacy_obs, |ui| {
                ui.label(
                    RichText::new(i18n::tr(lang, "OBS Studio Configuration Folder")).size(12.5),
                );
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    let edit = egui::TextEdit::singleline(&mut self.obs_dir_input)
                        .desired_width((ui.available_width() - 165.0).max(120.0));
                    ui.add(edit);

                    if ui.button(i18n::tr(lang, "Browse...")).clicked() {
                        let mut dialog = rfd::FileDialog::new().set_title(i18n::tr(
                            lang,
                            "Select Legacy OBS Studio Config Folder",
                        ));
                        if let Some(existing) = &self.options.obs_config_dir {
                            if existing.is_dir() {
                                dialog = dialog.set_directory(existing);
                            }
                        }
                        if let Some(folder) = dialog.pick_folder() {
                            self.obs_dir_input = folder.to_string_lossy().into_owned();
                            self.rescan_obs_directory();
                        }
                    }

                    if ui.button(i18n::tr(lang, "Re-scan")).clicked() {
                        self.rescan_obs_directory();
                    }
                });
            });
        });

        ui.add_space(10.0);

        if let Some(err) = &self.obs_inspect_error {
            banner_frame(Color32::from_rgb(56, 36, 24), yami::WARNING).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(err).size(12.0).color(yami::WARNING));
            });
        } else if let Some(obs) = &self.detected_obs {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(i18n::obs_discovered_header(
                        lang,
                        obs.profiles.len(),
                        obs.collections.len(),
                    ))
                    .strong()
                    .color(yami::SUCCESS),
                );
                ui.add_space(6.0);

                ui.columns(2, |cols| {
                    cols[0].label(
                        RichText::new(i18n::tr(lang, "Profiles"))
                            .strong()
                            .color(yami::TEXT_MUTED),
                    );
                    if obs.profiles.is_empty() {
                        cols[0].label(
                            RichText::new(i18n::tr(lang, "(none)")).color(yami::TEXT_MUTED),
                        );
                    } else {
                        for profile in &obs.profiles {
                            let badge = if profile.has_service_json {
                                " [service.json]"
                            } else {
                                ""
                            };
                            cols[0].label(format!("- {}{badge}", profile.display_name));
                        }
                    }

                    cols[1].label(
                        RichText::new(i18n::tr(lang, "Scene Collections"))
                            .strong()
                            .color(yami::TEXT_MUTED),
                    );
                    if obs.collections.is_empty() {
                        cols[1].label(
                            RichText::new(i18n::tr(lang, "(none)")).color(yami::TEXT_MUTED),
                        );
                    } else {
                        for col in &obs.collections {
                            let kb = col.size_bytes.div_ceil(1024);
                            cols[1].label(format!("- {} ({kb} KB)", col.display_name));
                        }
                    }
                });
            });
        } else {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(i18n::tr(
                        lang,
                        "No OBS Studio directory selected. Use Browse... to locate an existing \
                         obs-studio config folder, or proceed without migration.",
                    ))
                    .size(12.0)
                    .color(yami::TEXT_MUTED),
                );
            });
        }
    }

    /// Renders Step 4: Live Hardware Auto-Configuration recommendation.
    fn render_step_autoconfig(&mut self, ui: &mut egui::Ui) {
        let lang = self.options.language;
        ui.label(
            RichText::new(i18n::tr(lang, "Hardware Auto-Configuration"))
                .size(19.0)
                .strong()
                .color(yami::TEXT_PRIMARY),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(i18n::tr(
                lang,
                "ROBS inspected your CPU and memory to recommend balanced broadcast and \
                 crash-resilient Hybrid MP4 recording defaults.",
            ))
            .color(yami::TEXT_MUTED),
        );
        ui.add_space(10.0);

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.checkbox(
                &mut self.options.apply_hardware_autoconfig,
                RichText::new(i18n::autoconfig_profile_checkbox(
                    lang,
                    AUTOCONFIG_PROFILE_NAME,
                ))
                .strong(),
            );
            ui.add_space(8.0);

            egui::Grid::new("hardware_spec_grid")
                .num_columns(2)
                .spacing([24.0, 6.0])
                .show(ui, |ui| {
                    spec_row(
                        ui,
                        i18n::tr(lang, "Detected CPU"),
                        &i18n::cpu_cores_value(lang, self.recommendation.cpu_cores),
                    );
                    spec_row(
                        ui,
                        i18n::tr(lang, "Detected RAM"),
                        &format!("{} GB", self.recommendation.total_memory_gb),
                    );
                    spec_row(
                        ui,
                        i18n::tr(lang, "Base Canvas"),
                        &format!(
                            "{} x {}",
                            self.recommendation.canvas_width, self.recommendation.canvas_height
                        ),
                    );
                    spec_row(
                        ui,
                        i18n::tr(lang, "Scaled Output"),
                        &format!(
                            "{} x {} @ {} FPS",
                            self.recommendation.output_width,
                            self.recommendation.output_height,
                            self.recommendation.fps
                        ),
                    );
                    spec_row(
                        ui,
                        i18n::tr(lang, "Bitrate (Video / Audio)"),
                        &format!(
                            "{} kbps / {} kbps",
                            self.recommendation.video_bitrate_kbps,
                            self.recommendation.audio_bitrate_kbps
                        ),
                    );
                    spec_row(
                        ui,
                        i18n::tr(lang, "Recording Format"),
                        &format!("Hybrid MP4 ({})", self.recommendation.recording_format),
                    );
                });
        });

        ui.add_space(10.0);

        banner_frame(Color32::from_rgb(28, 38, 62), yami::ACCENT).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(i18n::hardware_summary(lang, &self.recommendation))
                    .size(12.5)
                    .color(yami::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(i18n::tr(
                    lang,
                    "Note: If legacy OBS migration creates global.toml, your migrated active profile is preserved.",
                ))
                .size(11.5)
                .color(yami::TEXT_MUTED),
            );
        });
    }

    /// Renders Step 5: Live animated background progress or clean Finish page.
    fn render_step_complete(&mut self, ui: &mut egui::Ui) {
        let lang = self.options.language;
        if let Some(task) = &self.install_task {
            self.render_installing_progress(ui, task);
            return;
        }

        let Some(result) = self.install_result.clone() else {
            ui.label(
                RichText::new(i18n::tr(lang, "Preparing installation...")).color(yami::TEXT_MUTED),
            );
            return;
        };

        match result {
            Ok(report) => {
                // Clean green checkmark header.
                banner_frame(Color32::from_rgb(24, 48, 39), yami::SUCCESS).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        paint_status_badge(ui, 34.0, yami::SUCCESS, StatusBadgeKind::Check);
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            let title = if self.options.dry_run {
                                i18n::tr(lang, "Dry-Run Preview Complete")
                            } else {
                                i18n::tr(lang, "ROBS Studio Installation Complete")
                            };
                            ui.label(
                                RichText::new(title)
                                    .size(17.5)
                                    .strong()
                                    .color(yami::SUCCESS),
                            );
                            ui.label(
                                RichText::new(i18n::installed_to(lang, &self.options.install_dir))
                                    .size(12.0)
                                    .color(yami::TEXT_PRIMARY),
                            );
                        });
                    });
                });

                if let Some(err) = &self.launch_error {
                    ui.add_space(8.0);
                    banner_frame(Color32::from_rgb(58, 28, 32), yami::ERROR).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(err).size(12.0).color(yami::ERROR));
                    });
                }

                ui.add_space(10.0);

                // Launch ROBS Studio checkbox (checked by default when binary is present).
                let can_launch = !self.options.dry_run && self.resolved_launch_binary().is_some();
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add_enabled(
                        can_launch,
                        egui::Checkbox::new(
                            &mut self.launch_on_finish,
                            RichText::new(i18n::tr(lang, "Launch ROBS Studio when setup closes"))
                                .strong()
                                .color(yami::TEXT_PRIMARY),
                        ),
                    );
                    if !can_launch {
                        let note = if self.options.dry_run {
                            i18n::tr(lang, "Disabled in dry-run preview mode.")
                        } else {
                            i18n::tr(
                                lang,
                                "ROBS Studio binary was not installed (check Installation details below).",
                            )
                        };
                        ui.label(RichText::new(note).size(11.5).color(yami::TEXT_MUTED));
                    } else if !report.warnings.is_empty() {
                        ui.label(
                            RichText::new(i18n::completed_with_warnings(
                                lang,
                                report.warnings.len(),
                            ))
                            .size(11.5)
                            .color(yami::WARNING),
                        );
                    }
                });

                // Migration summary card.
                if let Some(mig) = &report.migration_report {
                    ui.add_space(10.0);
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(i18n::tr(lang, "Legacy OBS Migration Summary"))
                                .strong()
                                .color(yami::ACCENT_LIGHT),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(i18n::migration_summary_line(
                                lang,
                                mig.global_migrated,
                                mig.profiles_migrated.len(),
                                mig.collections_migrated.len(),
                            ))
                            .size(12.5),
                        );
                        for (name, stats) in &mig.collections_migrated {
                            ui.label(
                                RichText::new(i18n::collection_stats_line(
                                    lang,
                                    name,
                                    stats.scenes_imported,
                                    stats.sources_imported,
                                    stats.filters_imported,
                                    stats.transitions_imported,
                                ))
                                .size(11.5)
                                .color(yami::TEXT_MUTED),
                            );
                        }
                    });
                }

                // Collapsed detailed installation log so end users see a clean Finish screen.
                ui.add_space(10.0);
                card_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::CollapsingHeader::new(
                        RichText::new(i18n::tr(lang, "Installation details"))
                            .strong()
                            .color(yami::TEXT_PRIMARY),
                    )
                    .id_salt("install_details_log")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        Frame::new()
                            .fill(yami::BG_SURFACE)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                for step in &report.steps_log {
                                    ui.label(
                                        RichText::new(format!("[OK] {step}"))
                                            .size(11.5)
                                            .color(yami::TEXT_PRIMARY),
                                    );
                                }
                                for warn in &report.warnings {
                                    ui.label(
                                        RichText::new(format!("[!] {warn}"))
                                            .size(11.5)
                                            .color(yami::WARNING),
                                    );
                                }
                            });
                    });
                });
            }
            Err(err) => {
                banner_frame(Color32::from_rgb(58, 28, 32), yami::ERROR).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        paint_status_badge(ui, 34.0, yami::ERROR, StatusBadgeKind::Error);
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(i18n::tr(lang, "Installation Failed"))
                                    .size(17.0)
                                    .strong()
                                    .color(yami::ERROR),
                            );
                            ui.label(RichText::new(err).color(yami::TEXT_PRIMARY));
                        });
                    });
                });
            }
        }
    }

    /// Renders the smooth animated background progress card during installation.
    fn render_installing_progress(&self, ui: &mut egui::Ui, task: &BackgroundInstallTask) {
        let lang = self.options.language;
        ui.label(
            RichText::new(i18n::tr(lang, "Installing ROBS Studio"))
                .size(20.0)
                .strong()
                .color(yami::TEXT_PRIMARY),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new(i18n::tr(
                lang,
                "Please wait while Setup installs ROBS Studio on your computer.",
            ))
            .color(yami::TEXT_MUTED),
        );
        ui.add_space(16.0);

        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let pct = (task.displayed_fraction * 100.0).round().clamp(1.0, 99.0) as u32;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::tr_progress_status(lang, &task.status_text))
                        .strong()
                        .color(yami::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{pct}%"))
                            .strong()
                            .color(yami::ACCENT_LIGHT),
                    );
                });
            });
            ui.add_space(10.0);

            paint_animated_progress_bar(
                ui,
                task.displayed_fraction,
                task.started_at.elapsed().as_secs_f32(),
            );

            ui.add_space(10.0);
            ui.label(
                RichText::new(i18n::destination_line(lang, &self.options.install_dir))
                    .size(12.0)
                    .color(yami::TEXT_MUTED),
            );
        });
    }

    /// Renders the bottom navigation bar (`Cancel`, `< Back`, `Next >`, `Install`, `Finish`).
    fn render_footer(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let installing = self.is_installing();
        let lang = self.options.language;

        ui.horizontal(|ui| {
            if self.step != WizardStep::InstallAndComplete {
                if ui.button(i18n::tr(lang, "Cancel")).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            } else if installing {
                ui.label(
                    RichText::new(i18n::tr(lang, "Installing in background..."))
                        .size(12.0)
                        .color(yami::TEXT_MUTED),
                );
            } else if self.options.dry_run {
                ui.label(
                    RichText::new(i18n::tr(
                        lang,
                        "Dry-run preview mode - no disk changes made",
                    ))
                    .size(11.5)
                    .color(yami::WARNING),
                );
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match self.step {
                    WizardStep::Welcome | WizardStep::InstallLocation | WizardStep::ObsMigration => {
                        if accent_button(ui, i18n::tr(lang, "Next >")).clicked() {
                            if let Some(next) = self.step.next() {
                                self.step = next;
                            }
                        }
                        if let Some(prev) = self.step.prev() {
                            ui.add_space(6.0);
                            if ui.button(i18n::tr(lang, "< Back")).clicked() {
                                self.step = prev;
                            }
                        }
                    }
                    WizardStep::HardwareAutoConfig => {
                        let install_label = if self.options.dry_run {
                            i18n::tr(lang, "Preview Install")
                        } else {
                            i18n::tr(lang, "Install")
                        };
                        if accent_button(ui, install_label).clicked() {
                            self.trigger_install();
                        }
                        ui.add_space(6.0);
                        if ui.button(i18n::tr(lang, "< Back")).clicked() {
                            self.step = WizardStep::ObsMigration;
                        }
                    }
                    WizardStep::InstallAndComplete => {
                        if installing {
                            ui.add_enabled(
                                false,
                                egui::Button::new(i18n::tr(lang, "Installing..."))
                                    .min_size(Vec2::new(105.0, 28.0)),
                            );
                        } else if matches!(self.install_result, Some(Ok(_))) {
                            if accent_button(ui, i18n::tr(lang, "Finish")).clicked() {
                                if self.launch_on_finish
                                    && !self.options.dry_run
                                    && self.resolved_launch_binary().is_some()
                                {
                                    self.launch_robs(&ctx);
                                } else {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                            }
                        } else {
                            if ui.button(i18n::tr(lang, "Close")).clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            ui.add_space(6.0);
                            if accent_button(ui, i18n::tr(lang, "Retry Install")).clicked() {
                                self.trigger_install();
                            }
                            ui.add_space(6.0);
                            if ui.button(i18n::tr(lang, "< Back")).clicked() {
                                self.step = WizardStep::HardwareAutoConfig;
                            }
                        }
                    }
                }
            });
        });
    }
}

impl eframe::App for SetupWizardApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.last_title_language != self.options.language {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(
                i18n::window_title(self.options.language).to_owned(),
            ));
            self.last_title_language = self.options.language;
        }
        if self.poll_install() {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }

        egui::Panel::left("wizard_sidebar")
            .exact_size(SIDEBAR_WIDTH)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(yami::BG_SIDEBAR)
                    .inner_margin(Margin::symmetric(16, 12))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(34, 38, 48))),
            )
            .show(ui, |ui| {
                self.render_sidebar(ui);
            });

        egui::Panel::bottom("wizard_footer")
            .exact_size(52.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(yami::BG_CARD)
                    .inner_margin(Margin::symmetric(18, 12))
                    .stroke(Stroke::new(1.0, yami::BORDER)),
            )
            .show(ui, |ui| {
                self.render_footer(ui);
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(yami::BG_WINDOW)
                    .inner_margin(Margin::symmetric(22, 18)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.step {
                        WizardStep::Welcome => self.render_step_welcome(ui),
                        WizardStep::InstallLocation => self.render_step_location(ui),
                        WizardStep::ObsMigration => self.render_step_obs_migration(ui),
                        WizardStep::HardwareAutoConfig => self.render_step_autoconfig(ui),
                        WizardStep::InstallAndComplete => self.render_step_complete(ui),
                    });
            });
    }
}

/// Embedded 256x256 transparent ROBS Studio logo PNG used for the installer window/taskbar icon.
const SETUP_ICON_PNG: &[u8] = include_bytes!("../../../docs/robs-logo-icon.png");

/// Decodes the embedded ROBS logo PNG into [`egui::IconData`] for the OS titlebar and taskbar.
fn load_setup_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(SETUP_ICON_PNG).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

/// Launches the native `egui` setup wizard window (`760x520`, Yami dark theme + native OS fonts).
///
/// # Errors
///
/// Propagates any windowing or graphics initialization error from [`eframe::run_native`].
pub fn run_wizard(initial_options: InstallOptions) -> eframe::Result {
    let title = i18n::window_title(initial_options.language);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(title)
        .with_inner_size([760.0, 520.0])
        .with_min_inner_size([680.0, 480.0]);
    if let Some(icon) = load_setup_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        title,
        native_options,
        Box::new(move |cc| {
            apply_setup_theme(&cc.egui_ctx);
            Ok(Box::new(SetupWizardApp::new(initial_options)))
        }),
    )
}

/// Status icon kind for custom vector status badges.
#[derive(Copy, Clone, Debug)]
enum StatusBadgeKind {
    /// Green completion checkmark.
    Check,
    /// Red error cross.
    Error,
}

/// Paints a custom crisp vector ROBS gear + studio swirl emblem using [`egui::Painter`].
fn paint_robs_emblem(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    let center = rect.center();
    let outer_r = size * 0.45;
    let body_r = size * 0.37;

    // Subtle dark outer halo.
    painter.circle_filled(center, outer_r + 2.5, Color32::from_rgb(26, 32, 48));

    // 8 precision gear teeth around the perimeter.
    let tooth_count = 8;
    for i in 0..tooth_count {
        let angle = (i as f32 / tooth_count as f32) * TAU;
        let half_w = 0.19;
        let p0 = polar(center, body_r - 1.5, angle - half_w);
        let p1 = polar(center, outer_r, angle - half_w * 0.65);
        let p2 = polar(center, outer_r, angle + half_w * 0.65);
        let p3 = polar(center, body_r - 1.5, angle + half_w);
        painter.add(egui::Shape::convex_polygon(
            vec![p0, p1, p2, p3],
            yami::ACCENT,
            Stroke::NONE,
        ));
    }

    // Main metallic gear ring and obsidian core.
    painter.circle_filled(center, body_r, yami::ACCENT);
    painter.circle_filled(center, body_r * 0.78, yami::BG_SIDEBAR);
    painter.circle_stroke(center, body_r, Stroke::new(1.2, yami::ACCENT_LIGHT));

    // 3-blade studio swirl arcs inside the obsidian core.
    let swirl_r = body_r * 0.56;
    for blade in 0..3 {
        let base_angle = (blade as f32 / 3.0) * TAU - 0.5;
        let mut pts = Vec::with_capacity(10);
        for step in 0..10 {
            let t = step as f32 / 9.0;
            let r = swirl_r * (0.28 + 0.72 * t);
            let a = base_angle + t * 1.45;
            pts.push(polar(center, r, a));
        }
        painter.add(egui::Shape::line(
            pts,
            Stroke::new(size * 0.068, yami::TEXT_PRIMARY),
        ));
    }

    // Center hub dot.
    painter.circle_filled(center, size * 0.085, yami::ACCENT_LIGHT);
}

/// Converts polar offset `(radius, angle_radians)` around `center` into a [`Pos2`].
fn polar(center: Pos2, radius: f32, angle: f32) -> Pos2 {
    Pos2::new(
        center.x + radius * angle.cos(),
        center.y + radius * angle.sin(),
    )
}

/// Draws a vector checkmark centered at `center`.
fn paint_vector_checkmark(
    painter: &egui::Painter,
    center: Pos2,
    scale: f32,
    color: Color32,
    width: f32,
) {
    let p1 = Pos2::new(center.x - scale * 0.85, center.y + scale * 0.05);
    let p2 = Pos2::new(center.x - scale * 0.18, center.y + scale * 0.72);
    let p3 = Pos2::new(center.x + scale * 0.92, center.y - scale * 0.62);
    painter.line_segment([p1, p2], Stroke::new(width, color));
    painter.line_segment([p2, p3], Stroke::new(width, color));
}

/// Paints a circular status badge with a crisp vector checkmark or cross.
fn paint_status_badge(ui: &mut egui::Ui, size: f32, color: Color32, kind: StatusBadgeKind) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    let center = rect.center();
    let radius = size * 0.46;

    painter.circle_filled(center, radius, color);
    match kind {
        StatusBadgeKind::Check => {
            paint_vector_checkmark(painter, center, radius * 0.56, Color32::WHITE, 2.5);
        }
        StatusBadgeKind::Error => {
            let d = radius * 0.42;
            painter.line_segment(
                [Pos2::new(center.x - d, center.y - d), Pos2::new(center.x + d, center.y + d)],
                Stroke::new(2.5, Color32::WHITE),
            );
            painter.line_segment(
                [Pos2::new(center.x + d, center.y - d), Pos2::new(center.x - d, center.y + d)],
                Stroke::new(2.5, Color32::WHITE),
            );
        }
    }
}

/// Paints a smooth Yami-styled progress bar with a moving luminous highlight sweep.
fn paint_animated_progress_bar(ui: &mut egui::Ui, fraction: f32, elapsed_secs: f32) {
    let height = 14.0;
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let painter = ui.painter();
    let rounding = CornerRadius::same(7);

    // Track background.
    painter.rect_filled(rect, rounding, yami::BG_SURFACE);
    painter.rect_stroke(
        rect,
        rounding,
        Stroke::new(1.0, yami::BORDER),
        egui::StrokeKind::Inside,
    );

    let clamped = fraction.clamp(0.03, 1.0);
    let fill_width = (rect.width() * clamped).max(height);
    let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_width, rect.height()));
    painter.rect_filled(fill_rect, rounding, yami::ACCENT);

    // Animated sheen gliding across the filled portion.
    let sheen_w = 64.0_f32.min(fill_rect.width());
    let cycle = (elapsed_secs * 0.85).fract();
    let sheen_x = fill_rect.left() - sheen_w + cycle * (fill_rect.width() + sheen_w);
    let sheen_rect = Rect::from_min_size(
        Pos2::new(sheen_x.max(fill_rect.left()), fill_rect.top()),
        Vec2::new(
            (sheen_x + sheen_w).min(fill_rect.right()) - sheen_x.max(fill_rect.left()),
            fill_rect.height(),
        ),
    );
    if sheen_rect.width() > 2.0 {
        painter.rect_filled(
            sheen_rect,
            rounding,
            Color32::from_rgba_unmultiplied(150, 185, 255, 75),
        );
    }
}

/// Standard Yami card container frame.
fn card_frame() -> Frame {
    Frame::new()
        .fill(yami::BG_CARD)
        .stroke(Stroke::new(1.0, yami::BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
}

/// Highlighted banner container frame with custom fill and border color.
fn banner_frame(fill: Color32, border: Color32) -> Frame {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(12))
}

/// Primary Yami-accent action button.
fn accent_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).strong().color(yami::TEXT_PRIMARY))
            .fill(yami::ACCENT)
            .min_size(Vec2::new(105.0, 28.0)),
    )
}

/// Renders a bulleted architecture highlight row using a custom painted accent marker.
fn highlight_row(ui: &mut egui::Ui, title: &str, body: &str) {
    ui.horizontal_wrapped(|ui| {
        let (dot_rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 14.0), Sense::hover());
        ui.painter()
            .circle_filled(dot_rect.center(), 3.0, yami::ACCENT_LIGHT);
        ui.label(RichText::new(title).strong().color(yami::TEXT_PRIMARY));
        ui.label(RichText::new("-").color(yami::TEXT_MUTED));
        ui.label(RichText::new(body).color(yami::TEXT_MUTED));
    });
}

/// Renders a two-column hardware specification row inside an [`egui::Grid`].
fn spec_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(RichText::new(label).color(yami::TEXT_MUTED));
    ui.label(RichText::new(value).strong().color(yami::TEXT_PRIMARY));
    ui.end_row();
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    static WIZARD_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let id = WIZARD_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "robs_wizard_test_{label}_{}_{}_{}",
            std::process::id(),
            nanos,
            id
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn wizard_step_navigation_invariants() {
        assert_eq!(WizardStep::Welcome.prev(), None);
        assert_eq!(WizardStep::Welcome.next(), Some(WizardStep::InstallLocation));
        assert_eq!(
            WizardStep::InstallLocation.next(),
            Some(WizardStep::ObsMigration)
        );
        assert_eq!(
            WizardStep::ObsMigration.next(),
            Some(WizardStep::HardwareAutoConfig)
        );
        assert_eq!(
            WizardStep::HardwareAutoConfig.next(),
            Some(WizardStep::InstallAndComplete)
        );
        assert_eq!(WizardStep::InstallAndComplete.next(), None);

        for (i, step) in WizardStep::ALL.iter().enumerate() {
            assert_eq!(step.index(), i);
            assert!(!step.short_label().is_empty());
            assert!(
                step.short_label().is_ascii(),
                "wizard step label must remain pure ASCII"
            );
        }
    }

    #[test]
    fn wizard_app_rescan_and_background_dry_run_install_flow() {
        let sandbox = unique_temp_dir("wizard_flow");
        let obs_dir = sandbox.join("obs");
        fs::create_dir_all(obs_dir.join("basic/profiles/Default")).unwrap();
        fs::write(
            obs_dir.join("basic/profiles/Default/basic.ini"),
            "[General]\nName=Default Stream\n",
        )
        .unwrap();

        let opts = InstallOptions {
            install_dir: sandbox.join("install"),
            robs_config_dir: sandbox.join("config"),
            source_binary: None,
            auto_download: true,
            release_repo: crate::installer::DEFAULT_RELEASE_REPO.to_owned(),
            create_start_menu_shortcut: false,
            create_desktop_shortcut: false,
            register_uninstaller: false,
            migrate_legacy_obs: true,
            overwrite_obs_migration: false,
            obs_config_dir: None,
            apply_hardware_autoconfig: true,
            language: UiLanguage::EnUs,
            dry_run: true,
        };

        let mut app = SetupWizardApp::new(opts);
        assert_eq!(app.current_step(), WizardStep::Welcome);
        assert!(app.install_result().is_none());
        assert!(!app.is_installing());

        app.obs_dir_input = obs_dir.to_string_lossy().into_owned();
        app.rescan_obs_directory();
        assert!(app.detected_obs.is_some());
        assert!(app.obs_inspect_error.is_none());

        app.trigger_install();
        assert_eq!(app.current_step(), WizardStep::InstallAndComplete);

        let deadline = Instant::now() + Duration::from_secs(10);
        while app.poll_install() {
            assert!(
                Instant::now() < deadline,
                "background dry-run installation timed out"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(!app.is_installing());
        let res = app
            .install_result()
            .expect("install_result populated")
            .as_ref()
            .expect("dry-run succeeds");
        assert!(res.autoconfig_applied.is_some());

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn apply_setup_theme_configures_context_without_panicking() {
        let ctx = egui::Context::default();
        apply_setup_theme(&ctx);
        assert_eq!(
            ctx.style_of(egui::Theme::Dark).visuals.window_fill,
            yami::BG_WINDOW
        );
    }

    #[test]
    fn wizard_source_contains_zero_non_ascii_ui_glyphs() {
        let source = include_str!("wizard.rs");
        assert!(
            source.is_ascii(),
            "wizard.rs must remain 100% pure ASCII so no missing-glyph boxes appear on any OS"
        );
    }
}
