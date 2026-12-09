//! Core installation, uninstallation, hardware auto-configuration, legacy OBS migration
//! orchestration, and CLI argument parsing for `robs-setup`.
//!
//! Every installation step supports both real execution and non-mutating `--dry-run`
//! preview mode. Legacy OBS Studio migrations performed via [`robs_migrate::ObsMigrator`]
//! are strictly non-destructive: the source OBS Studio configuration directory is never
//! modified or deleted.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use robs_core::{
    AdvancedOutputConfig, AudioInfo, GlobalConfig, OutputMode, ProfileConfig, ScaleType,
    SimpleOutputConfig, UiLanguage, VideoInfo, detect_system_language, save_toml_atomic,
};
use robs_migrate::{
    MigrationOptions, MigrationReport, ObsMigrator, default_robs_config_dir,
    detect_obs_installation, inspect_obs_dir,
};
use serde::{Deserialize, Serialize};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use tracing::{info, warn};

/// Platform-specific executable name for the main ROBS Studio binary.
#[cfg(windows)]
pub const ROBS_BINARY_NAME: &str = "robs.exe";

/// Platform-specific executable name for the main ROBS Studio binary.
#[cfg(not(windows))]
pub const ROBS_BINARY_NAME: &str = "robs";

/// Name of the auto-configured profile written by the setup wizard.
pub const AUTOCONFIG_PROFILE_NAME: &str = "ROBS_AutoConfig";

/// System-wide Windows registry key under `HKLM` for Add/Remove Programs uninstaller registration.
#[cfg(windows)]
const WINDOWS_UNINSTALL_REG_KEY_HKLM: &str =
    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\ROBS";

/// Per-user Windows registry fallback key under `HKCU` when running without Administrator rights.
#[cfg(windows)]
const WINDOWS_UNINSTALL_REG_KEY_HKCU: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\ROBS";

/// Creates a [`Command`] configured to suppress console window creation on Windows
/// (`CREATE_NO_WINDOW`, `0x0800_0000`), ensuring no CMD console window ever flashes
/// while running helper tools (`curl.exe`, `gh`, `powershell.exe`, `reg.exe`).
fn hidden_command<S: AsRef<OsStr>>(program: S) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Notifies the Windows Shell (Explorer and Start Menu) that file/icon associations have
/// changed so newly installed executables and `.lnk` shortcuts immediately display their
/// embedded ROBS logo instead of a stale cached generic icon.
#[cfg(target_os = "windows")]
fn notify_windows_shell_icon_change() {
    use std::ffi::c_void;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHChangeNotify(
            wEventId: i32,
            uFlags: u32,
            dwItem1: *const c_void,
            dwItem2: *const c_void,
        );
    }

    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    const SHCNF_IDLIST: u32 = 0x0000;

    // SAFETY: Standard Win32 shell notification with null PIDLs refreshing Explorer/Start Menu icon caches.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

/// Hardware-tuned video, audio, and recording settings recommended for the host machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareRecommendation {
    /// Detected logical CPU core count (clamped to at least 1).
    pub cpu_cores: usize,
    /// Detected total physical system RAM in gigabytes (rounded to nearest GiB).
    pub total_memory_gb: u64,
    /// Recommended base compositing canvas width in pixels.
    pub canvas_width: u32,
    /// Recommended base compositing canvas height in pixels.
    pub canvas_height: u32,
    /// Recommended scaled output width in pixels.
    pub output_width: u32,
    /// Recommended scaled output height in pixels.
    pub output_height: u32,
    /// Recommended output frame rate in frames per second.
    pub fps: u32,
    /// Recommended video encoding bitrate in kilobits per second.
    pub video_bitrate_kbps: u32,
    /// Recommended audio encoding bitrate in kilobits per second.
    pub audio_bitrate_kbps: u32,
    /// Recommended recording container format (e.g. `"hybrid_mp4"`).
    pub recording_format: String,
    /// Human-readable summary explaining the selected hardware tier.
    pub summary: String,
}

impl HardwareRecommendation {
    /// Converts this recommendation into a ready-to-save [`ProfileConfig`].
    #[must_use]
    pub fn to_profile_config(&self) -> ProfileConfig {
        let downscaling =
            self.canvas_width != self.output_width || self.canvas_height != self.output_height;
        let recording_dir = default_recordings_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        ProfileConfig {
            name: AUTOCONFIG_PROFILE_NAME.to_owned(),
            video: VideoInfo {
                base_width: self.canvas_width,
                base_height: self.canvas_height,
                output_width: self.output_width,
                output_height: self.output_height,
                fps_num: self.fps,
                fps_den: 1,
                scale_type: if downscaling {
                    ScaleType::Lanczos
                } else {
                    ScaleType::Bicubic
                },
                ..VideoInfo::default()
            },
            audio: AudioInfo::default(),
            output_mode: OutputMode::Simple,
            simple_output: SimpleOutputConfig {
                video_bitrate_kbps: self.video_bitrate_kbps,
                audio_bitrate_kbps: self.audio_bitrate_kbps,
                recording_format: self.recording_format.clone(),
                recording_path: recording_dir.clone(),
                ..SimpleOutputConfig::default()
            },
            advanced_output: AdvancedOutputConfig {
                record_format: self.recording_format.clone(),
                record_path: recording_dir,
                ..AdvancedOutputConfig::default()
            },
            ..ProfileConfig::default()
        }
    }
}

/// Computes a [`HardwareRecommendation`] from explicit CPU core count and RAM (in GiB).
///
/// Tier rules:
/// - `>= 8` cores and `>= 16` GB RAM -> `1920x1080` canvas & output at `60` FPS, `6000` kbps, `160` kbps audio, Hybrid MP4.
/// - `>= 4` cores and `>= 8` GB RAM -> `1920x1080` canvas downscaled to `1280x720` at `60` FPS, `4500` kbps, `160` kbps audio, Hybrid MP4.
/// - `>= 4` cores and `< 8` GB RAM -> `1920x1080` canvas & output at `30` FPS, `4500` kbps, `160` kbps audio, Hybrid MP4.
/// - `< 4` cores -> `1280x720` canvas & output at `30` FPS, `2500` kbps, `128` kbps audio, Hybrid MP4.
#[must_use]
pub fn recommend_for_specs(cpu_cores: usize, total_memory_gb: u64) -> HardwareRecommendation {
    let cores = cpu_cores.max(1);

    if cores >= 8 && total_memory_gb >= 16 {
        HardwareRecommendation {
            cpu_cores: cores,
            total_memory_gb,
            canvas_width: 1920,
            canvas_height: 1080,
            output_width: 1920,
            output_height: 1080,
            fps: 60,
            video_bitrate_kbps: 6000,
            audio_bitrate_kbps: 160,
            recording_format: "hybrid_mp4".to_owned(),
            summary: format!(
                "High-performance system ({cores} cores, {total_memory_gb} GB RAM): \
                 1080p60 at 6000 kbps (Hybrid MP4)."
            ),
        }
    } else if cores >= 4 && total_memory_gb >= 8 {
        HardwareRecommendation {
            cpu_cores: cores,
            total_memory_gb,
            canvas_width: 1920,
            canvas_height: 1080,
            output_width: 1280,
            output_height: 720,
            fps: 60,
            video_bitrate_kbps: 4500,
            audio_bitrate_kbps: 160,
            recording_format: "hybrid_mp4".to_owned(),
            summary: format!(
                "Balanced mid-tier system ({cores} cores, {total_memory_gb} GB RAM): \
                 1080p canvas -> 720p60 output at 4500 kbps (Hybrid MP4)."
            ),
        }
    } else if cores >= 4 {
        HardwareRecommendation {
            cpu_cores: cores,
            total_memory_gb,
            canvas_width: 1920,
            canvas_height: 1080,
            output_width: 1920,
            output_height: 1080,
            fps: 30,
            video_bitrate_kbps: 4500,
            audio_bitrate_kbps: 160,
            recording_format: "hybrid_mp4".to_owned(),
            summary: format!(
                "Standard quad-core system ({cores} cores, {total_memory_gb} GB RAM): \
                 1080p30 at 4500 kbps (Hybrid MP4)."
            ),
        }
    } else {
        HardwareRecommendation {
            cpu_cores: cores,
            total_memory_gb,
            canvas_width: 1280,
            canvas_height: 720,
            output_width: 1280,
            output_height: 720,
            fps: 30,
            video_bitrate_kbps: 2500,
            audio_bitrate_kbps: 128,
            recording_format: "hybrid_mp4".to_owned(),
            summary: format!(
                "Compact / low-power system ({cores} cores, {total_memory_gb} GB RAM): \
                 720p30 at 2500 kbps (Hybrid MP4)."
            ),
        }
    }
}

/// Inspects the host system's CPU cores and total RAM via [`sysinfo::System`] and returns
/// tuned OBS-equivalent broadcast and recording recommendations.
#[must_use]
pub fn recommend_hardware_config() -> HardwareRecommendation {
    let refresh = RefreshKind::nothing()
        .with_cpu(CpuRefreshKind::nothing())
        .with_memory(MemoryRefreshKind::nothing().with_ram());
    let sys = System::new_with_specifics(refresh);

    let cpu_cores = sys.cpus().len().max(
        std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1),
    );
    // Round to nearest GiB so 15.8-15.9 GiB reported by Windows with reserved RAM maps to 16 GB.
    const GIB: u64 = 1024 * 1024 * 1024;
    let total_memory_bytes = sys.total_memory();
    let total_memory_gb = (total_memory_bytes.saturating_add(GIB / 2)) / GIB;

    recommend_for_specs(cpu_cores, total_memory_gb)
}

/// Returns the platform-default ROBS installation directory.
///
/// - Windows: `%ProgramFiles%\ROBS` (typically `C:\Program Files\ROBS`)
/// - Linux / macOS: `~/.local/bin`
#[must_use]
pub fn default_install_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("ProgramFiles")
            .filter(|pf| !pf.is_empty())
            .map(|pf| PathBuf::from(pf).join("ROBS"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\ROBS"))
    }
    #[cfg(not(windows))]
    {
        dirs::home_dir()
            .map(|h| h.join(".local").join("bin"))
            .unwrap_or_else(|| PathBuf::from("/usr/local/bin"))
    }
}

/// Returns the default recordings directory (`Videos` folder when available).
#[must_use]
fn default_recordings_dir() -> Option<PathBuf> {
    dirs::video_dir().or_else(dirs::home_dir)
}

/// Default GitHub repository (`owner/repo`) used for auto-downloading release binaries.
pub const DEFAULT_RELEASE_REPO: &str = "robs-foundation/robs";

/// Returns the GitHub Release asset filename for the current OS and architecture.
#[must_use]
pub const fn platform_release_asset_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "robs-windows-x86_64.exe"
    }
    #[cfg(target_os = "macos")]
    {
        "robs-macos-arm64.tar.gz"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "robs-linux-x86_64.tar.gz"
    }
}

/// Returns the direct GitHub Releases latest-download URL for the current platform.
#[must_use]
pub fn latest_release_download_url(repo: &str) -> String {
    format!(
        "https://github.com/{repo}/releases/latest/download/{}",
        platform_release_asset_name()
    )
}

/// Attempts to locate an adjacent `robs.exe` / `robs-windows-x86_64.exe` (Windows) or `robs`
/// (Unix) binary next to the currently executing `robs-setup` binary.
#[must_use]
pub fn detect_adjacent_robs_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let parent = exe.parent()?;
    for name in [ROBS_BINARY_NAME, platform_release_asset_name()] {
        let candidate = parent.join(name);
        if candidate.is_file() && !same_filesystem_path(&exe, &candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Configuration options controlling a ROBS installation run.
#[derive(Clone, Debug)]
pub struct InstallOptions {
    /// Target directory where the `robs` executable and uninstaller are installed.
    pub install_dir: PathBuf,
    /// Target ROBS configuration directory (`global.toml`, `profiles/`, `scenes/`).
    pub robs_config_dir: PathBuf,
    /// Optional path to the `robs` / `robs.exe` binary to copy into [`Self::install_dir`].
    pub source_binary: Option<PathBuf>,
    /// Automatically download the latest ROBS release binary from GitHub if no local binary
    /// is found next to `robs-setup`.
    pub auto_download: bool,
    /// GitHub `owner/repo` slug used when [`Self::auto_download`] is enabled.
    pub release_repo: String,
    /// Create a Start Menu shortcut (Windows) or `.desktop` application entry (Linux).
    pub create_start_menu_shortcut: bool,
    /// Create a Desktop shortcut pointing to ROBS Studio.
    pub create_desktop_shortcut: bool,
    /// Install native uninstaller (`uninstall.exe` on Windows, `uninstall.sh` on Unix)
    /// and register Add/Remove Programs entry on Windows.
    pub register_uninstaller: bool,
    /// Run 1:1 non-destructive migration from a legacy OBS Studio configuration directory.
    pub migrate_legacy_obs: bool,
    /// Overwrite previously migrated files in [`Self::robs_config_dir`] during OBS migration.
    pub overwrite_obs_migration: bool,
    /// Path to the legacy OBS Studio configuration root (`%APPDATA%\obs-studio`, etc.).
    pub obs_config_dir: Option<PathBuf>,
    /// Generate a hardware-tuned `profiles/ROBS_AutoConfig.toml` profile.
    pub apply_hardware_autoconfig: bool,
    /// Preferred UI display language written to a freshly initialized `global.toml`.
    pub language: UiLanguage,
    /// Preview every installation step without modifying the filesystem or Windows registry.
    pub dry_run: bool,
}

impl Default for InstallOptions {
    fn default() -> Self {
        let obs_config_dir = detect_obs_installation().map(|install| install.config_root);
        let migrate_legacy_obs = obs_config_dir.is_some();

        Self {
            install_dir: default_install_dir(),
            robs_config_dir: default_robs_config_dir(),
            source_binary: detect_adjacent_robs_binary(),
            auto_download: true,
            release_repo: DEFAULT_RELEASE_REPO.to_owned(),
            create_start_menu_shortcut: true,
            create_desktop_shortcut: true,
            register_uninstaller: true,
            migrate_legacy_obs,
            overwrite_obs_migration: false,
            obs_config_dir,
            apply_hardware_autoconfig: true,
            language: detect_system_language(),
            dry_run: false,
        }
    }
}

/// Real-time progress snapshot emitted during [`execute_install_with_progress`].
#[derive(Clone, Debug, PartialEq)]
pub struct InstallProgress {
    /// Normalized completion fraction in `[0.0, 1.0]`.
    pub fraction: f32,
    /// Human-readable description of the currently active installation stage.
    pub status: String,
}

/// Detailed outcome report produced by [`execute_install`].
#[derive(Clone, Debug, Default)]
pub struct InstallReport {
    /// Path to the installed `robs` executable, if copied/downloaded (or planned during `--dry-run`).
    pub installed_binary: Option<PathBuf>,
    /// Filesystem paths of all Start Menu / Desktop shortcuts created (or planned).
    pub shortcuts_created: Vec<PathBuf>,
    /// Path to the installed uninstaller (`uninstall.exe` on Windows, `uninstall.sh` on Unix), if any.
    pub uninstaller_script: Option<PathBuf>,
    /// Report returned by [`ObsMigrator::migrate`] if legacy OBS migration ran.
    pub migration_report: Option<MigrationReport>,
    /// Hardware recommendation applied when auto-configuration was enabled.
    pub autoconfig_applied: Option<HardwareRecommendation>,
    /// Ordered human-readable log of every installation step performed.
    pub steps_log: Vec<String>,
    /// Non-fatal warnings encountered during installation.
    pub warnings: Vec<String>,
}

impl InstallReport {
    /// Formats a multi-line human-readable summary suitable for headless CLI output.
    #[must_use]
    pub fn format_summary(&self) -> String {
        let mut out = String::new();
        out.push_str("=== ROBS Studio Installation Summary ===\n");
        if let Some(bin) = &self.installed_binary {
            out.push_str(&format!("Binary:       {}\n", bin.display()));
        } else {
            out.push_str("Binary:       (not copied - standalone dev mode)\n");
        }
        out.push_str(&format!("Shortcuts:    {}\n", self.shortcuts_created.len()));
        if let Some(uninst) = &self.uninstaller_script {
            out.push_str(&format!("Uninstaller:  {}\n", uninst.display()));
        }
        if let Some(mig) = &self.migration_report {
            out.push_str(&format!(
                "OBS Migrated: global={}, {} profile(s), {} scene collection(s)\n",
                mig.global_migrated,
                mig.profiles_migrated.len(),
                mig.collections_migrated.len()
            ));
        }
        if let Some(rec) = &self.autoconfig_applied {
            out.push_str(&format!("Auto-Config:  {}\n", rec.summary));
        }
        out.push_str("\nSteps:\n");
        for step in &self.steps_log {
            out.push_str(&format!("  - {step}\n"));
        }
        if !self.warnings.is_empty() {
            out.push_str("\nWarnings:\n");
            for warning in &self.warnings {
                out.push_str(&format!("  ! {warning}\n"));
            }
        }
        out
    }
}

/// Executes the ROBS installation workflow according to `opts`.
///
/// Steps performed:
/// 1. Creates `install_dir` and `robs_config_dir` (skipped on `dry_run`).
/// 2. Copies local `robs.exe` / `robs` when found, or downloads the latest release binary
///    from GitHub when `auto_download` is enabled.
/// 3. Creates Start Menu and Desktop shortcuts, installs `uninstall.exe` (Windows) or
///    `uninstall.sh` (Unix), and registers Add/Remove Programs under `HKLM` (with graceful
///    `HKCU` fallback if not elevated) on Windows.
/// 4. Runs [`ObsMigrator::migrate`] non-destructively when `migrate_legacy_obs` is enabled
///    and `obs_config_dir` is provided.
/// 5. Writes `profiles/ROBS_AutoConfig.toml` and initializes `global.toml` (only if not
///    already written by OBS migration) when `apply_hardware_autoconfig` is enabled.
///
/// # Errors
///
/// Returns an error string if creating target directories, copying the executable, or
/// writing ROBS configuration files fails.
pub fn execute_install(opts: &InstallOptions) -> Result<InstallReport, String> {
    execute_install_with_progress(opts, |_| {})
}

/// Executes the ROBS installation workflow while reporting real-time [`InstallProgress`]
/// milestones to `on_progress`.
///
/// # Errors
///
/// Returns an error string if creating target directories, copying the executable, or
/// writing ROBS configuration files fails.
pub fn execute_install_with_progress<F>(
    opts: &InstallOptions,
    mut on_progress: F,
) -> Result<InstallReport, String>
where
    F: FnMut(InstallProgress),
{
    let mut emit = |fraction: f32, status: &str| {
        on_progress(InstallProgress {
            fraction: fraction.clamp(0.0, 1.0),
            status: status.to_owned(),
        });
    };

    let mut report = InstallReport::default();

    // 1. Create install_dir and robs_config_dir.
    emit(0.08, "Preparing installation directories...");
    if opts.dry_run {
        report.steps_log.push(format!(
            "[dry-run] Would ensure install directory exists: {}",
            opts.install_dir.display()
        ));
        report.steps_log.push(format!(
            "[dry-run] Would ensure ROBS config directory exists: {}",
            opts.robs_config_dir.display()
        ));
    } else {
        fs::create_dir_all(&opts.install_dir).map_err(|e| {
            format!(
                "failed to create install directory '{}': {e}",
                opts.install_dir.display()
            )
        })?;
        report.steps_log.push(format!(
            "Prepared install directory: {}",
            opts.install_dir.display()
        ));

        fs::create_dir_all(&opts.robs_config_dir).map_err(|e| {
            format!(
                "failed to create ROBS config directory '{}': {e}",
                opts.robs_config_dir.display()
            )
        })?;
        report.steps_log.push(format!(
            "Prepared ROBS config directory: {}",
            opts.robs_config_dir.display()
        ));
    }

    // 2. Copy local robs.exe / robs binary or download latest release from GitHub.
    let target_binary = opts.install_dir.join(ROBS_BINARY_NAME);
    match &opts.source_binary {
        Some(src) if src.is_file() => {
            emit(0.22, "Installing ROBS Studio application files...");
            if opts.dry_run {
                report.installed_binary = Some(target_binary.clone());
                report.steps_log.push(format!(
                    "[dry-run] Would copy '{}' -> '{}'",
                    src.display(),
                    target_binary.display()
                ));
            } else if same_filesystem_path(src, &target_binary) {
                report.installed_binary = Some(target_binary.clone());
                report.steps_log.push(format!(
                    "Binary already located at destination: {}",
                    target_binary.display()
                ));
            } else {
                install_binary_file(src, &target_binary)?;
                ensure_executable(&target_binary);
                report.installed_binary = Some(target_binary.clone());
                report.steps_log.push(format!(
                    "Installed ROBS binary: {}",
                    target_binary.display()
                ));
            }
        }
        Some(src) => {
            emit(0.22, "Checking ROBS Studio binary...");
            let msg = format!(
                "Configured source binary '{}' does not exist (standalone dev build); skipped binary copy.",
                src.display()
            );
            warn!("{msg}");
            report.warnings.push(msg.clone());
            report.steps_log.push(msg);
        }
        None if opts.auto_download => {
            emit(0.22, "Downloading ROBS Studio from GitHub & installing...");
            let repo = if opts.release_repo.trim().is_empty() {
                DEFAULT_RELEASE_REPO
            } else {
                opts.release_repo.trim()
            };
            let url = latest_release_download_url(repo);
            if opts.dry_run {
                report.installed_binary = Some(target_binary.clone());
                report.steps_log.push(format!(
                    "[dry-run] Would download latest ROBS binary from '{url}' -> '{}'",
                    target_binary.display()
                ));
            } else {
                match download_latest_robs_binary(repo, &target_binary) {
                    Ok(source_desc) => {
                        ensure_executable(&target_binary);
                        report.installed_binary = Some(target_binary.clone());
                        report.steps_log.push(format!(
                            "Downloaded and installed ROBS binary from {source_desc}: {}",
                            target_binary.display()
                        ));
                    }
                    Err(err) => {
                        let msg = format!(
                            "Auto-download of '{ROBS_BINARY_NAME}' from GitHub ({repo}) failed: {err}"
                        );
                        warn!("{msg}");
                        report.warnings.push(msg.clone());
                        report.steps_log.push(msg);
                    }
                }
            }
        }
        None => {
            emit(0.22, "Configuring ROBS Studio workspace...");
            let msg = format!(
                "No adjacent '{ROBS_BINARY_NAME}' found next to setup executable \
                 (auto-download disabled); skipped binary installation."
            );
            warn!("{msg}");
            report.warnings.push(msg.clone());
            report.steps_log.push(msg);
        }
    }

    // 3. Shortcuts, native uninstaller, and platform uninstaller registration.
    emit(0.62, "Creating shortcuts and registering uninstaller...");
    let shortcut_target = report
        .installed_binary
        .clone()
        .unwrap_or_else(|| target_binary.clone());
    setup_platform_integrations(opts, &shortcut_target, &mut report);

    #[cfg(target_os = "windows")]
    if !opts.dry_run {
        notify_windows_shell_icon_change();
    }

    // 4. Non-destructive legacy OBS Studio migration.
    if opts.migrate_legacy_obs {
        emit(0.78, "Migrating legacy OBS Studio profiles and scenes...");
        if let Some(obs_dir) = &opts.obs_config_dir {
            if opts.dry_run {
                match inspect_obs_dir(obs_dir) {
                    Ok(install) => {
                        report.steps_log.push(format!(
                            "[dry-run] Would non-destructively migrate OBS Studio from '{}' \
                             ({} profile(s), {} scene collection(s)) into '{}'",
                            install.config_root.display(),
                            install.profiles.len(),
                            install.collections.len(),
                            opts.robs_config_dir.display()
                        ));
                    }
                    Err(err) => {
                        let msg = format!(
                            "[dry-run] Could not inspect OBS directory '{}': {err}",
                            obs_dir.display()
                        );
                        report.warnings.push(msg.clone());
                        report.steps_log.push(msg);
                    }
                }
            } else {
                let mig_opts = MigrationOptions {
                    obs_config_root: obs_dir.clone(),
                    robs_config_root: opts.robs_config_dir.clone(),
                    import_global: true,
                    import_profiles: true,
                    import_collections: true,
                    overwrite_existing: opts.overwrite_obs_migration,
                    import_secrets: false,
                };
                match ObsMigrator::migrate(&mig_opts) {
                    Ok(mig_report) => {
                        report.steps_log.push(format!(
                            "Migrated legacy OBS Studio from '{}' (global={}, {} profile(s), {} scene collection(s))",
                            mig_report.obs_root.display(),
                            mig_report.global_migrated,
                            mig_report.profiles_migrated.len(),
                            mig_report.collections_migrated.len()
                        ));
                        for w in &mig_report.warnings {
                            report.warnings.push(format!("OBS migration: {w}"));
                        }
                        report.migration_report = Some(mig_report);
                    }
                    Err(err) => {
                        let msg = format!(
                            "Legacy OBS Studio migration from '{}' failed (source untouched): {err}",
                            obs_dir.display()
                        );
                        warn!("{msg}");
                        report.warnings.push(msg.clone());
                        report.steps_log.push(msg);
                    }
                }
            }
        } else {
            report.steps_log.push(
                "Legacy OBS Studio migration enabled, but no OBS config directory was selected; skipped."
                    .to_owned(),
            );
        }
    } else {
        report
            .steps_log
            .push("Legacy OBS Studio migration skipped per user options.".to_owned());
    }

    // 5. Hardware Auto-Configuration profile (`profiles/ROBS_AutoConfig.toml`) + optional `global.toml`.
    if opts.apply_hardware_autoconfig {
        emit(0.90, "Applying hardware auto-configuration profile...");
        let rec = recommend_hardware_config();
        let profile_path = opts
            .robs_config_dir
            .join("profiles")
            .join(format!("{AUTOCONFIG_PROFILE_NAME}.toml"));
        let global_path = opts.robs_config_dir.join("global.toml");

        if opts.dry_run {
            report.steps_log.push(format!(
                "[dry-run] Would write hardware auto-config profile '{}' ({})",
                profile_path.display(),
                rec.summary
            ));
            if !global_path.exists() {
                report.steps_log.push(format!(
                    "[dry-run] Would initialize '{}' with active_profile = \"{AUTOCONFIG_PROFILE_NAME}\"",
                    global_path.display()
                ));
            }
            report.autoconfig_applied = Some(rec);
        } else {
            let profile = rec.to_profile_config();
            save_toml_atomic(&profile_path, &profile).map_err(|e| {
                format!(
                    "failed to save auto-config profile '{}': {e}",
                    profile_path.display()
                )
            })?;
            report.steps_log.push(format!(
                "Wrote hardware auto-configuration profile: {} ({})",
                profile_path.display(),
                rec.summary
            ));

            if !global_path.exists() {
                let global = GlobalConfig {
                    active_profile: AUTOCONFIG_PROFILE_NAME.to_owned(),
                    language: opts.language.code().to_owned(),
                    ..GlobalConfig::default()
                };
                save_toml_atomic(&global_path, &global).map_err(|e| {
                    format!(
                        "failed to write global config '{}': {e}",
                        global_path.display()
                    )
                })?;
                report.steps_log.push(format!(
                    "Initialized '{}' with active_profile = \"{AUTOCONFIG_PROFILE_NAME}\", language = \"{}\"",
                    global_path.display(),
                    opts.language.code()
                ));
            } else {
                report.steps_log.push(format!(
                    "Preserved existing '{}' (already configured or migrated from OBS Studio).",
                    global_path.display()
                ));
            }

            report.autoconfig_applied = Some(rec);
        }
    } else {
        report
            .steps_log
            .push("Hardware auto-configuration skipped per user options.".to_owned());

        let global_path = opts.robs_config_dir.join("global.toml");
        if opts.language != UiLanguage::EnUs && !global_path.exists() {
            if opts.dry_run {
                report.steps_log.push(format!(
                    "[dry-run] Would initialize '{}' with language = \"{}\"",
                    global_path.display(),
                    opts.language.code()
                ));
            } else {
                let global = GlobalConfig {
                    language: opts.language.code().to_owned(),
                    ..GlobalConfig::default()
                };
                save_toml_atomic(&global_path, &global).map_err(|e| {
                    format!(
                        "failed to write global config '{}': {e}",
                        global_path.display()
                    )
                })?;
                report.steps_log.push(format!(
                    "Initialized '{}' with language = \"{}\"",
                    global_path.display(),
                    opts.language.code()
                ));
            }
        }
    }

    emit(1.0, "Installation complete.");

    info!(
        install_dir = %opts.install_dir.display(),
        dry_run = opts.dry_run,
        steps = report.steps_log.len(),
        warnings = report.warnings.len(),
        "completed ROBS setup execution"
    );

    Ok(report)
}

/// Removes the installed ROBS binary, shortcuts, uninstaller binary/script, and Windows
/// Add/Remove Programs (`HKLM` / `HKCU`) registration while preserving user configuration
/// files in `%APPDATA%\robs` (or platform equivalent).
///
/// # Errors
///
/// Returns an error string if removing the installed binary fails due to a filesystem error.
pub fn execute_uninstall(install_dir: &Path) -> Result<Vec<String>, String> {
    let mut log = Vec::new();
    let current_exe = std::env::current_exe().ok();

    // 0. On Windows, close any running ROBS process so its binary is not locked during removal.
    #[cfg(windows)]
    {
        for image_name in ["robs.exe", "robs-windows-x86_64.exe"] {
            if let Ok(output) = hidden_command("taskkill.exe")
                .args(["/IM", image_name, "/F"])
                .output()
            {
                if output.status.success() {
                    log.push(format!("Closed running process: {image_name}"));
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
        }
    }

    // 1. Remove installed binary (plus any alternate release exe name, `.old`, or `.tmp` leftovers).
    let bin_path = install_dir.join(ROBS_BINARY_NAME);
    if bin_path.exists() {
        fs::remove_file(&bin_path)
            .map_err(|e| format!("failed to remove '{}': {e}", bin_path.display()))?;
        log.push(format!("Removed ROBS binary: {}", bin_path.display()));
    } else {
        log.push(format!(
            "ROBS binary not present at '{}' (already removed).",
            bin_path.display()
        ));
    }
    let old_bin_path = backup_old_binary_path(&bin_path);
    if old_bin_path.exists() {
        let _ = fs::remove_file(&old_bin_path);
    }
    for extra_name in [
        "robs-windows-x86_64.exe",
        "robs-windows-x86_64.exe.old",
        "robs.exe.tmp",
        "uninstall.exe.old",
        "uninstall.exe.tmp",
    ] {
        let extra = install_dir.join(extra_name);
        if extra.is_file() {
            if fs::remove_file(&extra).is_ok() {
                log.push(format!("Removed leftover file: {}", extra.display()));
            }
        }
    }

    // 2. Remove native uninstaller executable and any legacy uninstaller script(s).
    #[cfg(windows)]
    let mut self_delete_exe: Option<PathBuf> = None;

    for uninstaller_name in ["uninstall.exe", "uninstall.cmd", "uninstall.sh"] {
        let uninstaller_path = install_dir.join(uninstaller_name);
        if uninstaller_path.exists() {
            let is_running_self = current_exe
                .as_ref()
                .is_some_and(|exe| same_filesystem_path(exe, &uninstaller_path));
            if is_running_self {
                #[cfg(windows)]
                {
                    self_delete_exe = Some(uninstaller_path.clone());
                }
                log.push(format!(
                    "Scheduled removal of running uninstaller: {}",
                    uninstaller_path.display()
                ));
                continue;
            }
            match fs::remove_file(&uninstaller_path) {
                Ok(()) => log.push(format!(
                    "Removed uninstaller: {}",
                    uninstaller_path.display()
                )),
                Err(err) => log.push(format!(
                    "Warning: could not remove '{}': {err}",
                    uninstaller_path.display()
                )),
            }
        }
    }

    // 3. Remove install_dir if it is now empty (never deletes unrelated files).
    if install_dir.is_dir() {
        match fs::remove_dir(install_dir) {
            Ok(()) => log.push(format!(
                "Removed empty install directory: {}",
                install_dir.display()
            )),
            Err(_) => log.push(format!(
                "Install directory '{}' retained (non-empty or in use).",
                install_dir.display()
            )),
        }
    }

    // 4. Remove Start Menu & Desktop shortcuts if present.
    for shortcut in known_shortcut_paths() {
        if shortcut.exists() {
            match fs::remove_file(&shortcut) {
                Ok(()) => log.push(format!("Removed shortcut: {}", shortcut.display())),
                Err(err) => log.push(format!(
                    "Warning: could not remove shortcut '{}': {err}",
                    shortcut.display()
                )),
            }
        }
    }

    // 5. Remove Windows Add/Remove Programs uninstall registration (HKLM, WOW6432Node, and HKCU).
    #[cfg(windows)]
    {
        const WINDOWS_UNINSTALL_REG_KEY_WOW64: &str =
            r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\ROBS Studio";
        for key in [
            WINDOWS_UNINSTALL_REG_KEY_HKLM,
            WINDOWS_UNINSTALL_REG_KEY_WOW64,
            WINDOWS_UNINSTALL_REG_KEY_HKCU,
        ] {
            match hidden_command("reg.exe")
                .args(["delete", key, "/f"])
                .output()
            {
                Ok(output) if output.status.success() => {
                    log.push(format!("Removed Windows uninstall registry entry: {key}"));
                }
                Ok(_) => {
                    log.push(format!(
                        "Windows uninstall registry entry not present: {key}"
                    ));
                }
                Err(err) => {
                    log.push(format!(
                        "Warning: failed to invoke reg.exe to remove uninstall key '{key}': {err}"
                    ));
                }
            }
        }

        // Refresh Windows Explorer / Start Menu shell cache immediately.
        notify_windows_shell_icon_change();

        // If uninstall.exe is deleting itself, spawn a hidden delayed cleanup rooted in `%TEMP%`
        // (never `install_dir`, which would lock `install_dir` from being removed) that retries
        // until the uninstaller process exits and removes both `uninstall.exe` and `install_dir`.
        if let Some(exe_path) = self_delete_exe {
            let exe_s = escape_powershell_single_quoted(&exe_path.to_string_lossy());
            let dir_s = escape_powershell_single_quoted(&install_dir.to_string_lossy());
            let script = format!(
                "for ($i = 0; $i -lt 20; $i++) {{ \
                     Start-Sleep -Milliseconds 250; \
                     if (Test-Path -LiteralPath '{exe_s}') {{ \
                         Remove-Item -LiteralPath '{exe_s}' -Force -ErrorAction SilentlyContinue \
                     }}; \
                     if (-not (Test-Path -LiteralPath '{exe_s}')) {{ break }} \
                 }}; \
                 if ((Test-Path -LiteralPath '{dir_s}') -and ((Get-ChildItem -LiteralPath '{dir_s}' -Force -ErrorAction SilentlyContinue | Measure-Object).Count -eq 0)) {{ \
                     Remove-Item -LiteralPath '{dir_s}' -Force -ErrorAction SilentlyContinue \
                 }}"
            );
            let _ = hidden_command("powershell.exe")
                .current_dir(std::env::temp_dir())
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    &script,
                ])
                .spawn();
        }
    }

    // 6. Explicitly preserve user configuration data.
    let config_dir = default_robs_config_dir();
    log.push(format!(
        "Preserved user configurations, profiles, and scene collections in: {}",
        config_dir.display()
    ));

    Ok(log)
}

/// Returns standard Start Menu and Desktop shortcut paths for the current platform.
#[must_use]
fn known_shortcut_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(start_menu) = start_menu_shortcut_path() {
        paths.push(start_menu);
    }
    if let Some(desktop) = desktop_shortcut_path() {
        paths.push(desktop);
    }
    #[cfg(windows)]
    {
        if let Some(roaming) = dirs::data_dir() {
            paths.push(
                roaming
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("ROBS Studio")
                    .join("ROBS Studio.lnk"),
            );
        }
        if let Some(program_data) = std::env::var_os("ProgramData").filter(|v| !v.is_empty()) {
            let programs = PathBuf::from(program_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs");
            paths.push(programs.join("ROBS Studio.lnk"));
            paths.push(programs.join("ROBS Studio").join("ROBS Studio.lnk"));
        }
        if let Some(public_dir) = std::env::var_os("PUBLIC").filter(|v| !v.is_empty()) {
            paths.push(PathBuf::from(public_dir).join("Desktop").join("ROBS Studio.lnk"));
        }
    }
    paths
}

/// Returns the Start Menu `.lnk` (Windows) or `.desktop` (Unix) path for ROBS Studio.
#[must_use]
fn start_menu_shortcut_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        dirs::data_dir().map(|d| {
            d.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("ROBS Studio.lnk")
        })
    }
    #[cfg(not(windows))]
    {
        dirs::data_local_dir().map(|d| d.join("applications").join("robs-studio.desktop"))
    }
}

/// Returns the Desktop shortcut path for ROBS Studio.
#[must_use]
fn desktop_shortcut_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        dirs::desktop_dir().map(|d| d.join("ROBS Studio.lnk"))
    }
    #[cfg(not(windows))]
    {
        dirs::desktop_dir().map(|d| d.join("ROBS Studio.desktop"))
    }
}

/// Creates OS shortcuts, installs the native uninstaller, and registers Add/Remove Programs
/// (best-effort on Windows registry / PowerShell COM calls so installation never aborts).
fn setup_platform_integrations(
    opts: &InstallOptions,
    target_binary: &Path,
    report: &mut InstallReport,
) {
    // Start Menu shortcut
    if opts.create_start_menu_shortcut {
        if let Some(link_path) = start_menu_shortcut_path() {
            create_shortcut_step(
                "Start Menu",
                &link_path,
                target_binary,
                &opts.install_dir,
                opts.dry_run,
                report,
            );
        } else {
            report
                .warnings
                .push("Could not determine Start Menu / Applications folder path.".to_owned());
        }
    }

    // Desktop shortcut
    if opts.create_desktop_shortcut {
        if let Some(link_path) = desktop_shortcut_path() {
            create_shortcut_step(
                "Desktop",
                &link_path,
                target_binary,
                &opts.install_dir,
                opts.dry_run,
                report,
            );
        } else {
            report
                .warnings
                .push("Could not determine user Desktop folder path.".to_owned());
        }
    }

    // Native uninstaller + Add/Remove Programs registration
    #[cfg(windows)]
    if opts.register_uninstaller {
        let uninstall_exe = opts.install_dir.join("uninstall.exe");
        if opts.dry_run {
            report.uninstaller_script = Some(uninstall_exe.clone());
            report.steps_log.push(format!(
                "[dry-run] Would install native uninstaller: {}",
                uninstall_exe.display()
            ));
            report.steps_log.push(format!(
                "[dry-run] Would register Windows Add/Remove Programs key: {WINDOWS_UNINSTALL_REG_KEY_HKLM}"
            ));
        } else {
            match install_windows_uninstaller_exe(&uninstall_exe) {
                Ok(()) => {
                    report.uninstaller_script = Some(uninstall_exe.clone());
                    report.steps_log.push(format!(
                        "Installed native uninstaller: {}",
                        uninstall_exe.display()
                    ));
                }
                Err(err) => {
                    let msg = format!(
                        "Failed to install native uninstaller '{}': {err}",
                        uninstall_exe.display()
                    );
                    warn!("{msg}");
                    report.warnings.push(msg);
                }
            }

            match register_windows_uninstaller(&opts.install_dir, &uninstall_exe, target_binary) {
                Ok(registered_key) => {
                    report.steps_log.push(format!(
                        "Registered Windows Add/Remove Programs entry: {registered_key}"
                    ));
                }
                Err(err) => {
                    let msg = format!(
                        "Could not register Windows Add/Remove Programs entry (non-fatal): {err}"
                    );
                    warn!("{msg}");
                    report.warnings.push(msg);
                }
            }
        }
    }

    #[cfg(not(windows))]
    if opts.register_uninstaller {
        let uninstall_sh = opts.install_dir.join("uninstall.sh");
        if opts.dry_run {
            report.uninstaller_script = Some(uninstall_sh.clone());
            report.steps_log.push(format!(
                "[dry-run] Would write uninstaller script: {}",
                uninstall_sh.display()
            ));
        } else {
            match write_unix_uninstaller_script(&uninstall_sh, &opts.install_dir) {
                Ok(()) => {
                    report.uninstaller_script = Some(uninstall_sh.clone());
                    report.steps_log.push(format!(
                        "Wrote uninstaller script: {}",
                        uninstall_sh.display()
                    ));
                }
                Err(err) => {
                    let msg = format!(
                        "Failed to write uninstaller script '{}': {err}",
                        uninstall_sh.display()
                    );
                    warn!("{msg}");
                    report.warnings.push(msg);
                }
            }
        }
    }
}

/// Creates a single shortcut (or logs a dry-run preview), appending to `report`.
fn create_shortcut_step(
    label: &str,
    link_path: &Path,
    target_binary: &Path,
    working_dir: &Path,
    dry_run: bool,
    report: &mut InstallReport,
) {
    if dry_run {
        report.shortcuts_created.push(link_path.to_path_buf());
        report.steps_log.push(format!(
            "[dry-run] Would create {label} shortcut: {} -> {}",
            link_path.display(),
            target_binary.display()
        ));
        return;
    }

    match create_platform_shortcut(link_path, target_binary, working_dir) {
        Ok(()) => {
            report.shortcuts_created.push(link_path.to_path_buf());
            report.steps_log.push(format!(
                "Created {label} shortcut: {}",
                link_path.display()
            ));
        }
        Err(err) => {
            let msg = format!(
                "Could not create {label} shortcut '{}' (non-fatal): {err}",
                link_path.display()
            );
            warn!("{msg}");
            report.warnings.push(msg);
        }
    }
}

/// Escapes single quotes for PowerShell single-quoted string literals (`'` -> `''`).
#[cfg_attr(not(windows), allow(dead_code))]
fn escape_powershell_single_quoted(value: &str) -> String {
    value.replace('\'', "''")
}

/// Formats the Windows Add/Remove Programs `UninstallString` for `uninstall_exe`.
#[cfg_attr(not(windows), allow(dead_code))]
fn format_windows_uninstall_string(uninstall_exe: &Path) -> String {
    format!("\"{}\" --uninstall", uninstall_exe.to_string_lossy())
}

/// Builds the PowerShell `WScript.Shell` script that creates a Windows `.lnk` shortcut
/// with its `IconLocation` explicitly pointing to resource index `0` of `target_binary`.
#[cfg_attr(not(windows), allow(dead_code))]
fn format_windows_shortcut_script(
    link_path: &Path,
    target_binary: &Path,
    working_dir: &Path,
) -> String {
    let link_s = escape_powershell_single_quoted(&link_path.to_string_lossy());
    let target_s = escape_powershell_single_quoted(&target_binary.to_string_lossy());
    let work_s = escape_powershell_single_quoted(&working_dir.to_string_lossy());

    format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $sc = $ws.CreateShortcut('{link_s}'); \
         $sc.TargetPath = '{target_s}'; \
         $sc.WorkingDirectory = '{work_s}'; \
         $sc.IconLocation = '{target_s},0'; \
         $sc.Description = 'ROBS Studio - Clean-Room Rust Broadcast Suite'; \
         $sc.Save()"
    )
}

/// Creates a `.lnk` shortcut on Windows via hidden PowerShell `WScript.Shell` COM automation.
#[cfg(windows)]
fn create_platform_shortcut(
    link_path: &Path,
    target_binary: &Path,
    working_dir: &Path,
) -> Result<(), String> {
    if let Some(parent) = link_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create shortcut parent dir: {e}"))?;
    }

    let script = format_windows_shortcut_script(link_path, target_binary, working_dir);

    let output = hidden_command("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .output()
        .map_err(|e| format!("failed to launch powershell.exe: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(if stderr.is_empty() {
            format!("powershell exited with status {}", output.status)
        } else {
            stderr
        })
    }
}

/// Creates an XDG `.desktop` launcher on Linux/macOS.
#[cfg(not(windows))]
fn create_platform_shortcut(
    link_path: &Path,
    target_binary: &Path,
    working_dir: &Path,
) -> Result<(), String> {
    if let Some(parent) = link_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create shortcut parent dir: {e}"))?;
    }

    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=ROBS Studio\n\
         Comment=Clean-Room Rust Broadcast & Recording Suite\n\
         Exec=\"{}\"\n\
         Path={}\n\
         Terminal=false\n\
         Categories=AudioVideo;Video;Recorder;\n",
        target_binary.display(),
        working_dir.display()
    );
    fs::write(link_path, content).map_err(|e| format!("failed to write desktop entry: {e}"))?;
    ensure_executable(link_path);
    Ok(())
}

/// Copies the currently running `robs-setup.exe` binary into `<install_dir>\uninstall.exe`
/// so Windows Add/Remove Programs invokes a native console-free executable.
#[cfg(windows)]
fn install_windows_uninstaller_exe(uninstall_exe: &Path) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current setup executable: {e}"))?;
    install_binary_file(&current_exe, uninstall_exe)
}

/// Writes `uninstall.sh` inside `install_dir` for Unix platforms.
#[cfg(not(windows))]
fn write_unix_uninstaller_script(script_path: &Path, install_dir: &Path) -> Result<(), String> {
    let dir_str = install_dir.to_string_lossy();
    let content = format!(
        "#!/usr/bin/env sh\n\
         set -e\n\
         rm -f \"{dir_str}/robs\"\n\
         rm -f \"$HOME/.local/share/applications/robs-studio.desktop\"\n\
         rm -f \"$HOME/Desktop/ROBS Studio.desktop\"\n\
         echo \"User configurations in ~/.config/robs were preserved.\"\n\
         echo \"ROBS Studio uninstalled.\"\n"
    );
    fs::write(script_path, content).map_err(|e| e.to_string())?;
    ensure_executable(script_path);
    Ok(())
}

/// Writes the Add/Remove Programs values into a specific Windows registry key via `reg.exe`.
#[cfg(windows)]
fn write_windows_uninstall_reg_key(
    reg_key: &str,
    install_dir: &Path,
    uninstall_exe: &Path,
    display_icon: &Path,
) -> Result<(), String> {
    let version = env!("CARGO_PKG_VERSION");
    let install_loc = install_dir.to_string_lossy().into_owned();
    let uninstall_str = format_windows_uninstall_string(uninstall_exe);
    let quiet_uninstall_str = format!("{uninstall_str} --silent");
    let icon_str = format!("{},0", display_icon.to_string_lossy());

    let entries: &[(&str, &str, &str)] = &[
        ("DisplayName", "REG_SZ", "ROBS Studio"),
        ("DisplayVersion", "REG_SZ", version),
        ("Publisher", "REG_SZ", "ROBS Contributors"),
        ("InstallLocation", "REG_SZ", &install_loc),
        ("UninstallString", "REG_SZ", &uninstall_str),
        ("QuietUninstallString", "REG_SZ", &quiet_uninstall_str),
        ("DisplayIcon", "REG_SZ", &icon_str),
        ("NoModify", "REG_DWORD", "1"),
        ("NoRepair", "REG_DWORD", "1"),
    ];

    for (name, reg_type, data) in entries {
        let output = hidden_command("reg.exe")
            .args([
                "add", reg_key, "/v", name, "/t", reg_type, "/d", data, "/f",
            ])
            .output()
            .map_err(|e| format!("failed to launch reg.exe: {e}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(format!("reg.exe failed for {name} in {reg_key}: {stderr}"));
        }
    }

    Ok(())
}

/// Registers ROBS Studio in Windows Add/Remove Programs under `HKLM` when elevated,
/// gracefully falling back to `HKCU` when running without Administrator privileges.
#[cfg(windows)]
fn register_windows_uninstaller(
    install_dir: &Path,
    uninstall_exe: &Path,
    display_icon: &Path,
) -> Result<&'static str, String> {
    match write_windows_uninstall_reg_key(
        WINDOWS_UNINSTALL_REG_KEY_HKLM,
        install_dir,
        uninstall_exe,
        display_icon,
    ) {
        Ok(()) => Ok(WINDOWS_UNINSTALL_REG_KEY_HKLM),
        Err(hklm_err) => {
            warn!(
                error = %hklm_err,
                "HKLM uninstall registration failed (likely non-elevated); falling back to HKCU"
            );
            write_windows_uninstall_reg_key(
                WINDOWS_UNINSTALL_REG_KEY_HKCU,
                install_dir,
                uninstall_exe,
                display_icon,
            )
            .map(|()| WINDOWS_UNINSTALL_REG_KEY_HKCU)
            .map_err(|hkcu_err| format!("HKLM failed ({hklm_err}); HKCU fallback failed ({hkcu_err})"))
        }
    }
}

/// Marks a file as executable (`0o755`) on Unix systems; no-op on Windows.
#[cfg(unix)]
fn ensure_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o755);
        let _ = fs::set_permissions(path, perms);
    }
}

/// Marks a file as executable (no-op on Windows).
#[cfg(not(unix))]
fn ensure_executable(_path: &Path) {}

/// Validates that a downloaded executable file looks like a real native binary
/// (at least 64 KiB and valid PE / ELF / Mach-O header magic).
fn validate_downloaded_binary(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("failed to stat downloaded binary '{}': {e}", path.display()))?;
    if meta.len() < 64 * 1024 {
        return Err(format!(
            "downloaded file '{}' is unexpectedly small ({} bytes)",
            path.display(),
            meta.len()
        ));
    }
    let bytes = fs::read(path)
        .map_err(|e| format!("failed to read downloaded binary '{}': {e}", path.display()))?;
    let header = &bytes[..bytes.len().min(4)];
    #[cfg(target_os = "windows")]
    let valid_magic = header.len() >= 2 && header[0] == b'M' && header[1] == b'Z';
    #[cfg(target_os = "linux")]
    let valid_magic = header == [0x7F, b'E', b'L', b'F'];
    #[cfg(target_os = "macos")]
    let valid_magic = matches!(
        header,
        [0xCF, 0xFA, 0xED, 0xFE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA]
    );
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    let valid_magic = true;

    if !valid_magic {
        return Err(format!(
            "downloaded file '{}' does not have a valid native executable header",
            path.display()
        ));
    }
    Ok(())
}

/// Returns ordered candidate executables for invoking GitHub CLI (`gh`).
///
/// Under UAC elevation on Windows, the elevated process `PATH` can omit user-installed CLI
/// directories, so standard `Program Files` locations for `gh.exe` are checked as fallbacks.
fn gh_cli_candidates() -> Vec<PathBuf> {
    let mut candidates = vec![PathBuf::from("gh")];

    #[cfg(windows)]
    {
        let mut push_unique = |path: PathBuf| {
            if !candidates.iter().any(|existing| {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
            }) {
                candidates.push(path);
            }
        };

        for env_var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Some(base) = std::env::var_os(env_var).filter(|v| !v.is_empty()) {
                push_unique(PathBuf::from(base).join("GitHub CLI").join("gh.exe"));
            }
        }
        push_unique(PathBuf::from(r"C:\Program Files\GitHub CLI\gh.exe"));
        push_unique(PathBuf::from(r"C:\Program Files (x86)\GitHub CLI\gh.exe"));
    }

    candidates
}

/// Returns the backup path (`<target>.old`) used when replacing an existing or currently
/// running binary.
fn backup_old_binary_path(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Copies `src` into `target`, gracefully handling an existing or currently running
/// executable on Windows by renaming `target` to `<target>.old` before copying.
///
/// On Windows, a running `.exe` cannot be overwritten in-place (`Access Denied`), but it
/// can be renamed to `robs.exe.old`, allowing the new binary to be copied cleanly into
/// `target`. Any stale `<target>.old` is cleaned up beforehand, and the newly moved backup
/// is deleted immediately after a successful copy when it is not locked by a running process.
fn install_binary_file(src: &Path, target: &Path) -> Result<(), String> {
    if same_filesystem_path(src, target) {
        return Ok(());
    }

    let old_path = backup_old_binary_path(target);
    if old_path.exists() {
        let _ = fs::remove_file(&old_path);
    }

    let mut moved_aside: Option<PathBuf> = None;
    if target.exists() {
        if fs::rename(target, &old_path).is_ok() {
            moved_aside = Some(old_path.clone());
        } else {
            let pid_backup = {
                let mut os = old_path.as_os_str().to_os_string();
                os.push(format!(".{}", std::process::id()));
                PathBuf::from(os)
            };
            if fs::rename(target, &pid_backup).is_ok() {
                moved_aside = Some(pid_backup);
            } else {
                let _ = fs::remove_file(target);
            }
        }
    }

    if let Err(err) = fs::copy(src, target) {
        if let Some(backup) = &moved_aside {
            let _ = fs::rename(backup, target);
        }
        return Err(format!(
            "failed to copy ROBS binary '{}' to '{}': {err}",
            src.display(),
            target.display()
        ));
    }

    if let Some(backup) = moved_aside {
        let _ = fs::remove_file(backup);
    }

    Ok(())
}

/// Downloads the latest ROBS release binary for the current OS from GitHub Releases into
/// `target_binary`.
///
/// Strategy:
/// 1. Direct HTTPS download via `curl` (`https://github.com/<repo>/releases/latest/download/<asset>`).
/// 2. Authenticated fallback via GitHub CLI (`gh release download`) for private repositories.
/// 3. PowerShell `Invoke-WebRequest` fallback on Windows.
fn download_latest_robs_binary(repo: &str, target_binary: &Path) -> Result<String, String> {
    let asset = platform_release_asset_name();
    let url = latest_release_download_url(repo);
    let staging_dir = target_binary
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".robs-download-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging_dir);
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("failed to create download staging dir: {e}"))?;

    let download_path = staging_dir.join(asset);
    let mut errors = Vec::new();
    let mut downloaded_from: Option<String> = None;

    // 1. Try curl (built into Windows 10/11, Linux, and macOS).
    #[cfg(windows)]
    let curl_bin = "curl.exe";
    #[cfg(not(windows))]
    let curl_bin = "curl";

    match hidden_command(curl_bin)
        .args(["-fsSL", "--retry", "2", "-o"])
        .arg(&download_path)
        .arg(&url)
        .output()
    {
        Ok(out) if out.status.success() && download_path.is_file() => {
            downloaded_from = Some(format!("GitHub Releases ({url})"));
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            errors.push(format!("curl exited {}: {stderr}", out.status));
        }
        Err(err) => {
            errors.push(format!("curl unavailable: {err}"));
        }
    }

    // 2. Fallback to `gh release download` (handles private repositories when signed in).
    if downloaded_from.is_none() {
        let mut attempted_gh = false;
        for gh_bin in gh_cli_candidates() {
            if gh_bin.is_absolute() && !gh_bin.is_file() {
                continue;
            }
            attempted_gh = true;
            let _ = fs::remove_file(&download_path);
            match hidden_command(&gh_bin)
                .args([
                    "release",
                    "download",
                    "--repo",
                    repo,
                    "--pattern",
                    asset,
                    "--dir",
                ])
                .arg(&staging_dir)
                .arg("--clobber")
                .output()
            {
                Ok(out) if out.status.success() && download_path.is_file() => {
                    downloaded_from = Some(format!("GitHub CLI ({repo} latest release)"));
                    break;
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                    errors.push(format!(
                        "gh release download ({}) failed: {stderr}",
                        gh_bin.display()
                    ));
                    break;
                }
                Err(err) => {
                    errors.push(format!("gh CLI ({}) unavailable: {err}", gh_bin.display()));
                }
            }
        }
        if !attempted_gh {
            errors.push("gh CLI unavailable".to_owned());
        }
    }

    // 3. Windows PowerShell Invoke-WebRequest fallback.
    #[cfg(windows)]
    if downloaded_from.is_none() {
        let _ = fs::remove_file(&download_path);
        let ps = format!(
            "$ProgressPreference = 'SilentlyContinue'; \
             Invoke-WebRequest -UseBasicParsing -Uri '{}' -OutFile '{}'",
            escape_powershell_single_quoted(&url),
            escape_powershell_single_quoted(&download_path.to_string_lossy()),
        );
        match hidden_command("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps,
            ])
            .output()
        {
            Ok(out) if out.status.success() && download_path.is_file() => {
                downloaded_from = Some(format!("GitHub Releases ({url})"));
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                errors.push(format!("Invoke-WebRequest failed: {stderr}"));
            }
            Err(err) => {
                errors.push(format!("PowerShell unavailable: {err}"));
            }
        }
    }

    let Some(source_desc) = downloaded_from else {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(errors.join("; "));
    };

    // Extract archive on Unix or move executable directly on Windows.
    let extracted_bin = if asset.ends_with(".tar.gz") {
        let extract_dir = staging_dir.join("extracted");
        fs::create_dir_all(&extract_dir)
            .map_err(|e| format!("failed to create extract dir: {e}"))?;
        let out = hidden_command("tar")
            .args(["-xzf"])
            .arg(&download_path)
            .args(["-C"])
            .arg(&extract_dir)
            .output()
            .map_err(|e| format!("failed to invoke tar: {e}"))?;
        if !out.status.success() {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(format!(
                "tar extraction failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        extract_dir.join(ROBS_BINARY_NAME)
    } else {
        download_path
    };

    if let Err(err) = validate_downloaded_binary(&extracted_bin) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    if let Err(err) = install_binary_file(&extracted_bin, target_binary) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }
    let _ = fs::remove_dir_all(&staging_dir);
    Ok(source_desc)
}

/// Returns `true` if `a` and `b` refer to the exact same path on disk.
fn same_filesystem_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Parsed command-line arguments for `robs-setup`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CliArgs {
    /// Run headless installation without launching the native GUI wizard (`--silent`).
    pub silent: bool,
    /// Optional override for the target installation directory (`--install-dir <DIR>`).
    pub install_dir: Option<PathBuf>,
    /// Optional override for the legacy OBS Studio configuration directory (`--obs-dir <DIR>`).
    pub obs_dir: Option<PathBuf>,
    /// Disable legacy OBS Studio migration (`--no-migrate`).
    pub no_migrate: bool,
    /// Overwrite previously migrated ROBS configs during OBS migration (`--overwrite-migration`).
    pub overwrite_migration: bool,
    /// Disable automatic GitHub Release download when no local `robs` binary is adjacent (`--no-download`).
    pub no_download: bool,
    /// Disable creation of Start Menu and Desktop shortcuts (`--no-shortcuts`).
    pub no_shortcuts: bool,
    /// Preview all installation steps without touching disk or registry (`--dry-run`).
    pub dry_run: bool,
    /// Uninstall ROBS from the target installation directory (`--uninstall`).
    pub uninstall: bool,
    /// Print CLI usage text and exit (`--help` / `-h`).
    pub help: bool,
}

impl CliArgs {
    /// Parses CLI flags from `std::env::args()`, skipping the binary path (`argv[0]`).
    ///
    /// # Errors
    ///
    /// Returns an error message if an unrecognized flag is supplied or a flag requiring
    /// a path value is missing its argument.
    pub fn parse_env() -> Result<Self, String> {
        Self::parse_from(std::env::args().skip(1))
    }

    /// Parses CLI flags from an arbitrary argument iterator (excluding `argv[0]`).
    ///
    /// Supports both `--flag VALUE` and `--flag=VALUE` forms for `--install-dir` and
    /// `--obs-dir`.
    ///
    /// # Errors
    ///
    /// Returns an error message on unknown flags or missing option values.
    pub fn parse_from<I, S>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut parsed = Self::default();
        let mut iter = args.into_iter().map(Into::into);

        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--silent" => parsed.silent = true,
                "--no-migrate" => parsed.no_migrate = true,
                "--overwrite-migration" => parsed.overwrite_migration = true,
                "--no-download" | "--offline" => parsed.no_download = true,
                "--no-shortcuts" => parsed.no_shortcuts = true,
                "--dry-run" => parsed.dry_run = true,
                "--uninstall" => parsed.uninstall = true,
                "--help" | "-h" => parsed.help = true,
                "--install-dir" => {
                    let value = iter
                        .next()
                        .filter(|v| !v.is_empty())
                        .ok_or_else(|| "missing directory value after --install-dir".to_owned())?;
                    parsed.install_dir = Some(PathBuf::from(value));
                }
                "--obs-dir" => {
                    let value = iter
                        .next()
                        .filter(|v| !v.is_empty())
                        .ok_or_else(|| "missing directory value after --obs-dir".to_owned())?;
                    parsed.obs_dir = Some(PathBuf::from(value));
                }
                other => {
                    if let Some(dir) = other.strip_prefix("--install-dir=") {
                        if dir.is_empty() {
                            return Err("empty directory value for --install-dir=".to_owned());
                        }
                        parsed.install_dir = Some(PathBuf::from(dir));
                    } else if let Some(dir) = other.strip_prefix("--obs-dir=") {
                        if dir.is_empty() {
                            return Err("empty directory value for --obs-dir=".to_owned());
                        }
                        parsed.obs_dir = Some(PathBuf::from(dir));
                    } else {
                        return Err(format!("unknown argument: '{other}'"));
                    }
                }
            }
        }

        Ok(parsed)
    }

    /// Converts parsed CLI flags into [`InstallOptions`] layered over [`InstallOptions::default`].
    #[must_use]
    pub fn to_install_options(&self) -> InstallOptions {
        let mut opts = InstallOptions::default();

        if let Some(dir) = &self.install_dir {
            opts.install_dir = dir.clone();
        }
        if let Some(obs_dir) = &self.obs_dir {
            opts.obs_config_dir = Some(obs_dir.clone());
            opts.migrate_legacy_obs = true;
        }
        if self.no_migrate {
            opts.migrate_legacy_obs = false;
        }
        if self.overwrite_migration {
            opts.overwrite_obs_migration = true;
        }
        if self.no_download {
            opts.auto_download = false;
        }
        if self.no_shortcuts {
            opts.create_start_menu_shortcut = false;
            opts.create_desktop_shortcut = false;
        }
        opts.dry_run = self.dry_run;

        opts
    }

    /// Returns formatted command-line usage documentation for `robs-setup`.
    #[must_use]
    pub const fn usage() -> &'static str {
        "ROBS Studio Setup - Native Installer, Hardware Auto-Configurator & OBS Migrator\n\
         \n\
         USAGE:\n\
             robs-setup [OPTIONS]\n\
         \n\
         OPTIONS:\n\
             --silent               Run headless installation without opening the GUI wizard\n\
             --install-dir <DIR>    Override target installation directory\n\
             --obs-dir <DIR>        Override legacy OBS Studio configuration directory\n\
             --no-migrate           Skip 1:1 non-destructive legacy OBS Studio migration\n\
             --overwrite-migration  Overwrite existing ROBS files when re-migrating OBS settings\n\
             --no-download          Disable auto-downloading latest ROBS binary from GitHub\n\
             --no-shortcuts         Skip Start Menu and Desktop shortcut creation\n\
             --dry-run              Preview all installation steps without modifying disk/registry\n\
             --uninstall            Uninstall ROBS binary, shortcuts, and uninstaller entry\n\
             -h, --help             Print this usage information and exit\n"
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use robs_core::{GlobalConfig, ProfileConfig, SceneCollection, load_json, load_toml};

    use super::*;

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "robs_setup_test_{label}_{}_{}_{}",
            std::process::id(),
            nanos,
            id
        ));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    /// Snapshots every relative file path and exact byte contents inside `root`.
    fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).expect("read_dir") {
                let entry = entry.expect("entry");
                let path = entry.path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    let rel = path.strip_prefix(base).unwrap().to_path_buf();
                    let bytes = fs::read(&path).expect("read file");
                    out.insert(rel, bytes);
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    fn seed_fake_obs_dir(obs_root: &Path) {
        fs::create_dir_all(obs_root).unwrap();
        fs::write(
            obs_root.join("global.ini"),
            "[Basic]\nProfile=TwitchMain\nSceneCollection=Studio Rig\n\
             [BasicWindow]\nStudioMode=true\n",
        )
        .unwrap();

        let prof_dir = obs_root.join("basic/profiles/TwitchMain");
        fs::create_dir_all(&prof_dir).unwrap();
        fs::write(
            prof_dir.join("basic.ini"),
            "[General]\nName=Twitch Main\n\
             [Video]\nBaseCX=1920\nBaseCY=1080\nOutputCX=1920\nOutputCY=1080\n\
             FPSType=0\nFPSCommon=60\n\
             [SimpleOutput]\nVBitrate=6000\nABitrate=160\nRecFormat2=hybrid_mp4\n",
        )
        .unwrap();
        fs::write(
            prof_dir.join("service.json"),
            r#"{"type":"rtmp_common","settings":{"service":"Twitch","server":"rtmp://live.twitch.tv/app","key":"live_test"}}"#,
        )
        .unwrap();

        let scenes_dir = obs_root.join("basic/scenes");
        fs::create_dir_all(&scenes_dir).unwrap();
        fs::write(
            scenes_dir.join("Studio_Rig.json"),
            r#"{
                "name": "Studio Rig",
                "version": 1,
                "resolution": { "x": 1920, "y": 1080 },
                "current_scene": "Main",
                "scene_order": [{ "name": "Main" }],
                "sources": [
                    {
                        "id": "color_source_v3",
                        "name": "BG",
                        "uuid": "11111111-1111-4111-8111-111111111111",
                        "settings": { "color": 4278190080, "width": 1920, "height": 1080 }
                    },
                    {
                        "id": "scene",
                        "name": "Main",
                        "uuid": "22222222-2222-4222-8222-222222222222",
                        "settings": {
                            "items": [
                                {
                                    "id": 1,
                                    "name": "BG",
                                    "source_uuid": "11111111-1111-4111-8111-111111111111",
                                    "visible": true
                                }
                            ]
                        }
                    }
                ]
            }"#,
        )
        .unwrap();
    }

    #[test]
    fn recommend_hardware_config_returns_valid_live_preset() {
        let rec = recommend_hardware_config();
        assert!(rec.cpu_cores >= 1);
        assert!(rec.canvas_width >= 1280);
        assert!(rec.canvas_height >= 720);
        assert!(rec.output_width >= 1280);
        assert!(rec.output_height >= 720);
        assert!(rec.fps == 30 || rec.fps == 60);
        assert!(rec.video_bitrate_kbps >= 2500);
        assert!(rec.audio_bitrate_kbps >= 128);
        assert_eq!(rec.recording_format, "hybrid_mp4");
        assert!(!rec.summary.is_empty());
    }

    #[test]
    fn recommend_for_specs_covers_all_hardware_tiers() {
        // High-end tier: >= 8 cores & >= 16 GB -> 1080p60 6000 kbps Hybrid MP4
        let high = recommend_for_specs(12, 32);
        assert_eq!(high.canvas_width, 1920);
        assert_eq!(high.canvas_height, 1080);
        assert_eq!(high.output_width, 1920);
        assert_eq!(high.output_height, 1080);
        assert_eq!(high.fps, 60);
        assert_eq!(high.video_bitrate_kbps, 6000);
        assert_eq!(high.audio_bitrate_kbps, 160);
        assert_eq!(high.recording_format, "hybrid_mp4");

        // Mid-tier (>= 4 cores & >= 8 GB): 1080p -> 720p60 4500 kbps
        let mid_60 = recommend_for_specs(6, 8);
        assert_eq!(mid_60.canvas_width, 1920);
        assert_eq!(mid_60.output_width, 1280);
        assert_eq!(mid_60.output_height, 720);
        assert_eq!(mid_60.fps, 60);
        assert_eq!(mid_60.video_bitrate_kbps, 4500);
        assert_eq!(mid_60.to_profile_config().video.scale_type, ScaleType::Lanczos);

        // Quad-core low RAM: 1080p30 4500 kbps
        let mid_30 = recommend_for_specs(4, 4);
        assert_eq!(mid_30.output_width, 1920);
        assert_eq!(mid_30.output_height, 1080);
        assert_eq!(mid_30.fps, 30);
        assert_eq!(mid_30.video_bitrate_kbps, 4500);

        // Low-power (< 4 cores): 720p30 2500 kbps
        let low = recommend_for_specs(2, 4);
        assert_eq!(low.canvas_width, 1280);
        assert_eq!(low.canvas_height, 720);
        assert_eq!(low.output_width, 1280);
        assert_eq!(low.output_height, 720);
        assert_eq!(low.fps, 30);
        assert_eq!(low.video_bitrate_kbps, 2500);
        assert_eq!(low.audio_bitrate_kbps, 128);

        // Edge case: 0 cores clamps to 1
        let zero = recommend_for_specs(0, 0);
        assert_eq!(zero.cpu_cores, 1);
        assert_eq!(zero.fps, 30);
    }

    #[test]
    fn default_install_dir_uses_system_program_files_on_windows() {
        let dir = default_install_dir();
        #[cfg(windows)]
        {
            assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some("ROBS"));
            let expected_parent = std::env::var_os("ProgramFiles")
                .filter(|pf| !pf.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
            assert_eq!(dir, expected_parent.join("ROBS"));
        }
        #[cfg(not(windows))]
        {
            assert!(dir.ends_with("bin"));
        }
    }

    #[test]
    fn windows_uninstall_string_quotes_executable_and_appends_flag() {
        let exe = PathBuf::from(r"C:\Program Files\ROBS\uninstall.exe");
        assert_eq!(
            format_windows_uninstall_string(&exe),
            "\"C:\\Program Files\\ROBS\\uninstall.exe\" --uninstall"
        );
    }

    #[test]
    fn cli_args_parsing_and_error_cases() {
        let empty = CliArgs::parse_from(Vec::<String>::new()).expect("empty args");
        assert_eq!(empty, CliArgs::default());

        let parsed = CliArgs::parse_from([
            "--silent",
            "--install-dir",
            "/tmp/robs-bin",
            "--obs-dir=/tmp/obs-studio",
            "--no-migrate",
            "--overwrite-migration",
            "--no-download",
            "--no-shortcuts",
            "--dry-run",
            "--uninstall",
            "--help",
        ])
        .expect("parse full args");

        assert!(parsed.silent);
        assert_eq!(parsed.install_dir, Some(PathBuf::from("/tmp/robs-bin")));
        assert_eq!(parsed.obs_dir, Some(PathBuf::from("/tmp/obs-studio")));
        assert!(parsed.no_migrate);
        assert!(parsed.overwrite_migration);
        assert!(parsed.no_download);
        assert!(parsed.no_shortcuts);
        assert!(parsed.dry_run);
        assert!(parsed.uninstall);
        assert!(parsed.help);

        let opts = parsed.to_install_options();
        assert_eq!(opts.install_dir, PathBuf::from("/tmp/robs-bin"));
        assert_eq!(opts.obs_config_dir, Some(PathBuf::from("/tmp/obs-studio")));
        assert!(!opts.migrate_legacy_obs);
        assert!(opts.overwrite_obs_migration);
        assert!(!opts.auto_download);
        assert!(!opts.create_start_menu_shortcut);
        assert!(!opts.create_desktop_shortcut);
        assert!(opts.dry_run);

        // Short help flag and offline alias
        let short_help = CliArgs::parse_from(["-h", "--offline"]).expect("parse -h --offline");
        assert!(short_help.help);
        assert!(short_help.no_download);

        // Error cases
        assert!(CliArgs::parse_from(["--install-dir"]).is_err());
        assert!(CliArgs::parse_from(["--install-dir="]).is_err());
        assert!(CliArgs::parse_from(["--obs-dir"]).is_err());
        assert!(CliArgs::parse_from(["--obs-dir="]).is_err());
        assert!(CliArgs::parse_from(["--bogus-flag"]).is_err());
    }

    #[test]
    fn end_to_end_install_with_fake_obs_binary_copy_migration_autoconfig_and_uninstall() {
        let sandbox = unique_temp_dir("e2e_full");
        let source_dir = sandbox.join("staging");
        let install_dir = sandbox.join("install");
        let robs_config_dir = sandbox.join("robs_config");
        let obs_config_dir = sandbox.join("obs_studio");

        fs::create_dir_all(&source_dir).unwrap();
        let fake_binary = source_dir.join(ROBS_BINARY_NAME);
        fs::write(&fake_binary, b"ROBS_FAKE_BINARY_PAYLOAD_V1").unwrap();

        seed_fake_obs_dir(&obs_config_dir);
        let obs_before = snapshot_tree(&obs_config_dir);

        let opts = InstallOptions {
            install_dir: install_dir.clone(),
            robs_config_dir: robs_config_dir.clone(),
            source_binary: Some(fake_binary.clone()),
            auto_download: false,
            release_repo: DEFAULT_RELEASE_REPO.to_owned(),
            create_start_menu_shortcut: false,
            create_desktop_shortcut: false,
            register_uninstaller: false,
            migrate_legacy_obs: true,
            overwrite_obs_migration: false,
            obs_config_dir: Some(obs_config_dir.clone()),
            apply_hardware_autoconfig: true,
            language: UiLanguage::EnUs,
            dry_run: false,
        };

        let mut progress_events = Vec::new();
        let report = execute_install_with_progress(&opts, |p| progress_events.push(p))
            .expect("execute_install succeeds");

        // Verify monotonic progress updates ending at 1.0.
        assert!(progress_events.len() >= 4);
        assert!(progress_events.first().unwrap().fraction > 0.0);
        assert!((progress_events.last().unwrap().fraction - 1.0).abs() < f32::EPSILON);
        for window in progress_events.windows(2) {
            assert!(window[0].fraction <= window[1].fraction);
            assert!(!window[0].status.is_empty());
        }

        // 1. Source OBS directory must have ZERO mutations.
        let obs_after = snapshot_tree(&obs_config_dir);
        assert_eq!(
            obs_before, obs_after,
            "legacy OBS Studio directory must never be modified"
        );

        // 2. Installed binary was copied accurately.
        let installed_bin = report
            .installed_binary
            .as_ref()
            .expect("binary should be installed");
        assert_eq!(installed_bin, &install_dir.join(ROBS_BINARY_NAME));
        assert_eq!(
            fs::read(installed_bin).unwrap(),
            b"ROBS_FAKE_BINARY_PAYLOAD_V1"
        );

        // 3. Migration report populated & migrated files load via robs_core.
        let mig = report
            .migration_report
            .as_ref()
            .expect("OBS migration report present");
        assert!(mig.global_migrated);
        assert_eq!(mig.profiles_migrated, vec!["Twitch Main".to_owned()]);
        assert_eq!(mig.collections_migrated.len(), 1);

        let migrated_global: GlobalConfig =
            load_toml(robs_config_dir.join("global.toml")).expect("load global.toml");
        // OBS-migrated global.toml active_profile MUST NOT be overwritten by autoconfig.
        assert_eq!(migrated_global.active_profile, "TwitchMain");
        assert!(migrated_global.ui.studio_mode);

        let migrated_scene: SceneCollection =
            load_json(robs_config_dir.join("scenes/Studio_Rig.json")).expect("load scene");
        assert_eq!(migrated_scene.name, "Studio Rig");
        assert_eq!(migrated_scene.scenes.len(), 1);

        // 4. Hardware auto-config profile written cleanly.
        assert!(report.autoconfig_applied.is_some());
        let autoconfig_profile: ProfileConfig =
            load_toml(robs_config_dir.join("profiles/ROBS_AutoConfig.toml"))
                .expect("load ROBS_AutoConfig.toml");
        assert_eq!(autoconfig_profile.name, AUTOCONFIG_PROFILE_NAME);
        assert_eq!(
            autoconfig_profile.simple_output.recording_format,
            "hybrid_mp4"
        );

        // 5. Formatted summary is non-empty and informative.
        let summary = report.format_summary();
        assert!(summary.contains("ROBS Studio Installation Summary"));
        assert!(summary.contains("OBS Migrated"));

        // 6. Uninstall removes installed binary & cleans empty install_dir while preserving configs!
        let uninstall_log = execute_uninstall(&install_dir).expect("uninstall succeeds");
        assert!(!installed_bin.exists());
        assert!(!install_dir.exists());
        assert!(robs_config_dir.join("global.toml").is_file());
        assert!(robs_config_dir.join("profiles/ROBS_AutoConfig.toml").is_file());
        assert!(
            uninstall_log
                .iter()
                .any(|line| line.contains("Preserved user configurations"))
        );

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn install_without_obs_initializes_global_toml_with_autoconfig_profile() {
        let sandbox = unique_temp_dir("no_obs_autoconfig");
        let install_dir = sandbox.join("install");
        let robs_config_dir = sandbox.join("robs_config");

        let opts = InstallOptions {
            install_dir,
            robs_config_dir: robs_config_dir.clone(),
            source_binary: None,
            auto_download: false,
            release_repo: DEFAULT_RELEASE_REPO.to_owned(),
            create_start_menu_shortcut: false,
            create_desktop_shortcut: false,
            register_uninstaller: false,
            migrate_legacy_obs: false,
            overwrite_obs_migration: false,
            obs_config_dir: None,
            apply_hardware_autoconfig: true,
            language: UiLanguage::EnUs,
            dry_run: false,
        };

        let report = execute_install(&opts).expect("install without OBS succeeds");
        // Missing adjacent binary emits a non-fatal warning rather than erroring.
        assert!(report.installed_binary.is_none());
        assert!(!report.warnings.is_empty());

        let global: GlobalConfig =
            load_toml(robs_config_dir.join("global.toml")).expect("load initialized global.toml");
        assert_eq!(global.active_profile, AUTOCONFIG_PROFILE_NAME);
        assert_eq!(global.language, "en-US");

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn install_persists_zh_cn_language_in_fresh_global_toml() {
        let sandbox = unique_temp_dir("zh_cn_lang");
        let install_dir = sandbox.join("install");
        let robs_config_dir = sandbox.join("robs_config");

        let opts = InstallOptions {
            install_dir,
            robs_config_dir: robs_config_dir.clone(),
            source_binary: None,
            auto_download: false,
            release_repo: DEFAULT_RELEASE_REPO.to_owned(),
            create_start_menu_shortcut: false,
            create_desktop_shortcut: false,
            register_uninstaller: false,
            migrate_legacy_obs: false,
            overwrite_obs_migration: false,
            obs_config_dir: None,
            apply_hardware_autoconfig: true,
            language: UiLanguage::ZhCn,
            dry_run: false,
        };

        execute_install(&opts).expect("install with zh-CN succeeds");

        let global: GlobalConfig =
            load_toml(robs_config_dir.join("global.toml")).expect("load initialized global.toml");
        assert_eq!(global.language, "zh-CN");

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn dry_run_leaves_filesystem_completely_untouched() {
        let sandbox = unique_temp_dir("dry_run");
        let install_dir = sandbox.join("never_created_install");
        let robs_config_dir = sandbox.join("never_created_config");
        let obs_config_dir = sandbox.join("obs_studio");
        seed_fake_obs_dir(&obs_config_dir);

        let fake_bin = sandbox.join(ROBS_BINARY_NAME);
        fs::write(&fake_bin, b"DRY_RUN_BIN").unwrap();

        let opts = InstallOptions {
            install_dir: install_dir.clone(),
            robs_config_dir: robs_config_dir.clone(),
            source_binary: Some(fake_bin),
            auto_download: false,
            release_repo: DEFAULT_RELEASE_REPO.to_owned(),
            create_start_menu_shortcut: true,
            create_desktop_shortcut: true,
            register_uninstaller: true,
            migrate_legacy_obs: true,
            overwrite_obs_migration: false,
            obs_config_dir: Some(obs_config_dir),
            apply_hardware_autoconfig: true,
            language: UiLanguage::EnUs,
            dry_run: true,
        };

        let report = execute_install(&opts).expect("dry-run succeeds");
        assert!(!install_dir.exists(), "dry-run must not create install_dir");
        assert!(
            !robs_config_dir.exists(),
            "dry-run must not create robs_config_dir"
        );
        assert!(report.installed_binary.is_some());
        assert!(report.uninstaller_script.is_some());
        assert!(report.autoconfig_applied.is_some());
        assert!(report.steps_log.iter().all(|s| s.starts_with("[dry-run]")));

        let _ = fs::remove_dir_all(&sandbox);
    }

    #[test]
    fn powershell_single_quote_escaping_handles_apostrophes() {
        assert_eq!(
            escape_powershell_single_quoted(r"C:\Users\O'Brien\ROBS Studio.lnk"),
            r"C:\Users\O''Brien\ROBS Studio.lnk"
        );
    }

    #[test]
    fn windows_shortcut_script_binds_embedded_executable_icon() {
        let link = PathBuf::from(r"C:\Users\O'Brien\Desktop\ROBS Studio.lnk");
        let target = PathBuf::from(r"C:\Program Files\ROBS\robs.exe");
        let work = PathBuf::from(r"C:\Program Files\ROBS");

        let script = format_windows_shortcut_script(&link, &target, &work);
        assert!(script.contains(r"$sc.TargetPath = 'C:\Program Files\ROBS\robs.exe';"));
        assert!(script.contains(r"$sc.IconLocation = 'C:\Program Files\ROBS\robs.exe,0';"));
        assert!(script.contains(r"O''Brien"));
    }

    #[test]
    fn gh_cli_candidates_include_path_and_windows_standard_locations() {
        let candidates = gh_cli_candidates();
        assert_eq!(candidates.first(), Some(&PathBuf::from("gh")));
        #[cfg(windows)]
        {
            assert!(
                candidates.iter().any(|p| p
                    .to_string_lossy()
                    .eq_ignore_ascii_case(r"C:\Program Files\GitHub CLI\gh.exe")),
                "expected 64-bit Program Files gh.exe fallback in {candidates:?}"
            );
            assert!(
                candidates.iter().any(|p| p
                    .to_string_lossy()
                    .eq_ignore_ascii_case(r"C:\Program Files (x86)\GitHub CLI\gh.exe")),
                "expected 32-bit Program Files (x86) gh.exe fallback in {candidates:?}"
            );
        }
    }

    #[test]
    fn install_binary_overwrites_existing_target() {
        let sandbox = unique_temp_dir("overwrite_bin");
        let src_v1 = sandbox.join("src_v1.bin");
        let src_v2 = sandbox.join("src_v2.bin");
        let target = sandbox.join(ROBS_BINARY_NAME);
        let stale_old = backup_old_binary_path(&target);

        assert!(
            stale_old
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == format!("{ROBS_BINARY_NAME}.old")),
            "backup path should append .old to full binary name"
        );

        fs::write(&src_v1, b"ROBS_BINARY_V1").unwrap();
        fs::write(&src_v2, b"ROBS_BINARY_V2_UPDATED").unwrap();

        // 1. Fresh install into non-existent destination.
        install_binary_file(&src_v1, &target).expect("fresh install succeeds");
        assert_eq!(fs::read(&target).unwrap(), b"ROBS_BINARY_V1");
        assert!(!stale_old.exists());

        // 2. Overwrite existing target while cleaning up a pre-existing stale `.old` file.
        fs::write(&stale_old, b"STALE_V0_LEFTOVER").unwrap();
        install_binary_file(&src_v2, &target).expect("overwrite succeeds");
        assert_eq!(fs::read(&target).unwrap(), b"ROBS_BINARY_V2_UPDATED");
        assert!(
            !stale_old.exists(),
            "unlocked .old backup should be cleaned up after successful overwrite"
        );

        // 3. Copying onto the exact same path is a safe no-op.
        install_binary_file(&target, &target).expect("same-path install is a no-op");
        assert_eq!(fs::read(&target).unwrap(), b"ROBS_BINARY_V2_UPDATED");

        // 4. Failed copy restores the previously installed binary via rollback.
        let missing_src = sandbox.join("does_not_exist.bin");
        assert!(install_binary_file(&missing_src, &target).is_err());
        assert_eq!(
            fs::read(&target).unwrap(),
            b"ROBS_BINARY_V2_UPDATED",
            "existing binary must be restored if replacement copy fails"
        );

        let _ = fs::remove_dir_all(&sandbox);
    }
}
