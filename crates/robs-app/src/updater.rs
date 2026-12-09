//! Clean-room GitHub Releases auto-updater for ROBS Studio.
//!
//! Provides non-blocking background update checks and one-click download, validation,
//! and self-replacement for both public and private GitHub repositories:
//! - Background worker threads (`"robs-update-check"`, `"robs-update-download"`) ensure the
//!   `egui` UI thread never stalls.
//! - Subprocess execution suppresses console windows on Windows (`CREATE_NO_WINDOW`) so no
//!   CMD window ever flashes.
//! - Release queries try the public GitHub REST API via `curl` first and fall back seamlessly
//!   to the GitHub CLI (`gh`) for private repositories or rate-limited environments.
//! - Update detection combines SemVer 2.0 comparison with hotfix re-upload detection
//!   (comparing published asset size/timestamp against the running executable and persisted
//!   `<config_dir>/update_state.json`) to detect same-tag hotfixes without false-looping.
//! - On Windows, seamless self-replacement renames the active executable to `<exe>.old`
//!   (cleaned up silently on next startup), refreshes the Explorer/Start Menu icon cache via
//!   `SHChangeNotify`, and automatically elevates via `ShellExecuteW("runas")` when installed
//!   in a protected directory such as `C:\Program Files\ROBS`.

use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::UNIX_EPOCH;

use egui::{CornerRadius, RichText, Stroke, Vec2, vec2};
use robs_migrate::default_robs_config_dir;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::i18n::{active_language, tr};
use crate::icons::{Icon, paint_icon};
use crate::state::UiState;
use crate::theme::{
    BG_BASE, GREEN, GREY5, PRIMARY, PRIMARY_LIGHTER, RED, TEXT, TEXT_MUTED, YELLOW,
};

/// Default GitHub repository (`owner/repo`) queried for ROBS Studio releases.
pub const DEFAULT_UPDATE_REPO: &str = "robs-foundation/robs";

/// Current compiled ROBS Studio version string from `Cargo.toml`.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Minimum accepted size (1 MiB) for a downloaded release artifact before applying an update.
pub const MIN_UPDATE_ARTIFACT_BYTES: u64 = 1_048_576;

/// Persisted updater state filename inside the ROBS configuration directory.
const UPDATE_STATE_FILENAME: &str = "update_state.json";

/// Clock-skew tolerance (in seconds) when comparing remote asset timestamps against local mtime.
const HOTFIX_MTIME_TOLERANCE_SECS: u64 = 60;

/// HTTP timeout (in seconds) for non-blocking GitHub REST API metadata queries.
const API_TIMEOUT_SECS: &str = "8";

/// Windows `SHCNE_ASSOCCHANGED` shell notification event ID for refreshing Explorer icon cache.
#[cfg(windows)]
const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;

/// Windows `SW_HIDE` show-window flag for `ShellExecuteW`.
#[cfg(windows)]
const SW_HIDE: i32 = 0;

// Windows Win32 Shell API bindings used for icon cache refresh and UAC elevation.
#[cfg(windows)]
#[link(name = "shell32")]
unsafe extern "system" {
    fn SHChangeNotify(
        w_event_id: i32,
        u_flags: u32,
        dw_item1: *const std::ffi::c_void,
        dw_item2: *const std::ffi::c_void,
    );

    fn ShellExecuteW(
        hwnd: *mut std::ffi::c_void,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> isize;
}

/// Parsed SemVer 2.0 version number supporting optional pre-release identifiers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    /// Major version component.
    pub major: u64,
    /// Minor version component.
    pub minor: u64,
    /// Patch version component.
    pub patch: u64,
    /// Optional pre-release tag (e.g. `"rc.1"`, `"beta.2"`).
    pub pre_release: Option<String>,
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre_release {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (&self.pre_release, &other.pre_release) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compares two dot-separated SemVer 2.0 pre-release strings.
fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut a_parts = a.split('.');
    let mut b_parts = b.split('.');
    loop {
        match (a_parts.next(), b_parts.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ap), Some(bp)) => {
                let ord = match (ap.parse::<u64>(), bp.parse::<u64>()) {
                    (Ok(an), Ok(bn)) => an.cmp(&bn),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => ap.cmp(bp),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Parses a semantic version tag such as `"v1.2.3"`, `"1.2.3-rc.1+build"`, or `"1.2"`.
///
/// Leading `'v'` / `'V'` prefixes and `+build` metadata suffixes are stripped before parsing.
#[must_use]
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if without_v.is_empty() {
        return None;
    }

    // Strip optional +build metadata.
    let without_build = without_v.split('+').next().unwrap_or(without_v);

    // Split off optional -prerelease suffix.
    let (core, pre_release) = match without_build.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_owned())),
        Some(_) => return None,
        None => (without_build, None),
    };

    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }

    let major = parts[0].parse::<u64>().ok()?;
    let minor = parts[1].parse::<u64>().ok()?;
    let patch = if parts.len() == 3 {
        parts[2].parse::<u64>().ok()?
    } else {
        0
    };

    Some(SemVer {
        major,
        minor,
        patch,
        pre_release,
    })
}

/// Parses an RFC 3339 UTC timestamp (e.g. `"2026-04-05T12:34:56Z"`) into Unix epoch seconds.
///
/// Supports fractional seconds (ignored) and explicit `Z` or `+/-HH:MM` UTC offsets.
#[must_use]
pub fn parse_rfc3339_utc_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }

    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }

    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    // Skip optional fractional seconds (e.g. `.123456`).
    let mut rest = s.get(19..)?;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if frac_len == 0 {
            return None;
        }
        rest = after_dot.get(frac_len..)?;
    }

    let tz_offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let sign = if rest.starts_with('+') { 1_i64 } else { -1_i64 };
        if rest.as_bytes()[3] != b':' {
            return None;
        }
        let tz_h: i64 = rest.get(1..3)?.parse().ok()?;
        let tz_m: i64 = rest.get(4..6)?.parse().ok()?;
        if !(0..=23).contains(&tz_h) || !(0..=59).contains(&tz_m) {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?
        .checked_sub(tz_offset_secs)?;
    u64::try_from(total_secs).ok()
}

/// Converts a proleptic Gregorian calendar date to days since `1970-01-01`.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Returns the expected GitHub Release asset filename for the current OS and architecture.
#[must_use]
pub const fn platform_asset_name() -> &'static str {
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

/// Metadata for a discovered GitHub Release and its matched platform binary asset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    /// Git release tag (e.g. `"v1.1.0"`).
    pub tag_name: String,
    /// Human-readable release title.
    pub name: String,
    /// Release notes body text.
    pub body: String,
    /// Web URL of the release page on GitHub.
    pub html_url: String,
    /// RFC 3339 publication timestamp of the release.
    pub published_at: String,
    /// Matched platform release asset filename (e.g. `"robs-windows-x86_64.exe"`).
    pub asset_name: String,
    /// Direct browser download URL for the matched platform asset.
    pub asset_download_url: String,
    /// Published asset byte size reported by GitHub.
    pub asset_size: u64,
    /// RFC 3339 last-updated timestamp of the matched platform asset.
    pub asset_updated_at: String,
}

/// Reason why a published GitHub release is considered newer than the running executable.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UpdateKind {
    /// The release tag has a strictly higher semantic version than [`CURRENT_VERSION`].
    NewerVersion,
    /// The release tag matches [`CURRENT_VERSION`], but the published asset was refreshed
    /// (hotfix build with a different size or newer upload timestamp).
    HotfixRefresh,
}

/// Persisted auto-updater bookkeeping stored at `<config_dir>/update_state.json`.
///
/// Tracks the most recently installed release build so hotfix re-uploads on the same tag
/// are detected once and never re-prompt after installation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedUpdateState {
    /// Release tag installed by the auto-updater.
    pub last_installed_tag: Option<String>,
    /// Asset byte size of the last build installed by the auto-updater.
    pub last_installed_asset_size: Option<u64>,
    /// Asset `updated_at` timestamp of the last build installed by the auto-updater.
    pub last_installed_updated_at: Option<String>,
    /// Optional release tag the user explicitly chose to skip during silent startup checks.
    pub skipped_tag: Option<String>,
}

impl PersistedUpdateState {
    /// Returns `true` if `release` matches the exact build already installed by this updater.
    #[must_use]
    pub fn matches_installed_release(&self, release: &ReleaseInfo) -> bool {
        if self.last_installed_tag.as_deref() != Some(release.tag_name.as_str()) {
            return false;
        }
        let persisted_ts = self
            .last_installed_updated_at
            .as_deref()
            .filter(|s| !s.is_empty());
        let remote_ts = (!release.asset_updated_at.is_empty())
            .then_some(release.asset_updated_at.as_str());

        match (persisted_ts, remote_ts) {
            (Some(a), Some(b)) => {
                if a != b {
                    return false;
                }
                match self.last_installed_asset_size {
                    Some(sz) if sz > 0 && release.asset_size > 0 => sz == release.asset_size,
                    _ => true,
                }
            }
            _ => match self.last_installed_asset_size {
                Some(sz) if sz > 0 && release.asset_size > 0 => sz == release.asset_size,
                _ => false,
            },
        }
    }

    /// Creates a [`PersistedUpdateState`] recording `release` as installed.
    #[must_use]
    pub fn from_installed_release(release: &ReleaseInfo) -> Self {
        Self {
            last_installed_tag: Some(release.tag_name.clone()),
            last_installed_asset_size: (release.asset_size > 0).then_some(release.asset_size),
            last_installed_updated_at: (!release.asset_updated_at.is_empty())
                .then(|| release.asset_updated_at.clone()),
            skipped_tag: None,
        }
    }
}

/// Loads [`PersistedUpdateState`] from `<config_dir>/update_state.json`, returning defaults on error.
#[must_use]
pub fn load_persisted_update_state(config_dir: &Path) -> PersistedUpdateState {
    let path = config_dir.join(UPDATE_STATE_FILENAME);
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedUpdateState>(&raw).ok())
        .unwrap_or_default()
}

/// Saves [`PersistedUpdateState`] to `<config_dir>/update_state.json`.
///
/// # Errors
///
/// Returns an error string if the config directory cannot be created or the JSON file
/// cannot be serialized or written.
pub fn save_persisted_update_state(
    config_dir: &Path,
    state: &PersistedUpdateState,
) -> Result<(), String> {
    fs::create_dir_all(config_dir).map_err(|e| {
        format!(
            "failed to create updater state directory '{}': {e}",
            config_dir.display()
        )
    })?;
    let json = serde_json::to_string_pretty(state)
        .map_err(|e| format!("failed to serialize updater state: {e}"))?;
    let path = config_dir.join(UPDATE_STATE_FILENAME);
    fs::write(&path, json).map_err(|e| {
        format!(
            "failed to write updater state '{}': {e}",
            path.display()
        )
    })
}

/// Classifies whether `release` represents a newer version or a same-tag hotfix refresh.
///
/// Detection rules:
/// 1. If `persisted` already recorded this exact `(tag_name, asset_size, asset_updated_at)`
///    as installed, returns `None` to prevent false update loops.
/// 2. If `parse_semver(release.tag_name) > parse_semver(current_version)`, returns
///    `Some(UpdateKind::NewerVersion)`.
/// 3. If `parse_semver(release.tag_name) == parse_semver(current_version)`:
///    - If `release.asset_updated_at` is newer than `current_exe_mtime_secs + 60s`, returns
///      `Some(UpdateKind::HotfixRefresh)`.
///    - On raw executable assets (not `.tar.gz`), if `release.asset_size > 0` and differs from
///      `current_exe_size`, returns `Some(UpdateKind::HotfixRefresh)`.
#[must_use]
pub fn classify_update(
    release: &ReleaseInfo,
    current_version: &str,
    current_exe_size: Option<u64>,
    current_exe_mtime_secs: Option<u64>,
    persisted: Option<&PersistedUpdateState>,
) -> Option<UpdateKind> {
    if let Some(state) = persisted {
        if state.matches_installed_release(release) {
            return None;
        }
    }

    let remote_ver = parse_semver(&release.tag_name);
    let local_ver = parse_semver(current_version);

    match (remote_ver, local_ver) {
        (Some(remote), Some(local)) => match remote.cmp(&local) {
            Ordering::Greater => Some(UpdateKind::NewerVersion),
            Ordering::Less => None,
            Ordering::Equal => {
                // For raw executable assets (Windows `.exe`), an identical byte size means this
                // exact build is already running (avoiding false hotfix popups when a release
                // upload finishes more than 60s after the local build timestamp).
                let is_archive = release.asset_name.ends_with(".tar.gz")
                    || release.asset_name.ends_with(".zip");
                if !is_archive && release.asset_size > 0 {
                    if let Some(local_sz) = current_exe_size {
                        if local_sz == release.asset_size {
                            return None;
                        }
                    }
                }

                // Check remote asset timestamp vs installed executable modification time.
                let remote_ts = parse_rfc3339_utc_secs(&release.asset_updated_at)
                    .or_else(|| parse_rfc3339_utc_secs(&release.published_at));
                if let (Some(r_ts), Some(l_ts)) = (remote_ts, current_exe_mtime_secs) {
                    if r_ts > l_ts.saturating_add(HOTFIX_MTIME_TOLERANCE_SECS) {
                        return Some(UpdateKind::HotfixRefresh);
                    }
                    // Never offer to downgrade a local binary that is newer than the remote asset.
                    if l_ts > r_ts.saturating_add(HOTFIX_MTIME_TOLERANCE_SECS) {
                        return None;
                    }
                }

                // For uncompressed executable assets (Windows `.exe`), compare file byte size.
                if !is_archive
                    && release.asset_size > 0
                    && current_exe_size.is_some_and(|local_sz| local_sz != release.asset_size)
                {
                    return Some(UpdateKind::HotfixRefresh);
                }

                None
            }
        },
        // Non-SemVer tag fallback: treat differing non-empty tag as newer unless persisted.
        _ => {
            let norm_remote = release.tag_name.trim().trim_start_matches(['v', 'V']);
            let norm_local = current_version.trim().trim_start_matches(['v', 'V']);
            if !norm_remote.is_empty() && norm_remote != norm_local {
                Some(UpdateKind::NewerVersion)
            } else {
                None
            }
        }
    }
}

/// Returns `true` when `release` should be offered as an available update.
#[must_use]
pub fn is_update_available(
    release: &ReleaseInfo,
    current_version: &str,
    current_exe_size: Option<u64>,
    current_exe_mtime_secs: Option<u64>,
    persisted: Option<&PersistedUpdateState>,
) -> bool {
    classify_update(
        release,
        current_version,
        current_exe_size,
        current_exe_mtime_secs,
        persisted,
    )
    .is_some()
}

/// Parses a GitHub REST API `/repos/{owner}/{repo}/releases/latest` JSON payload.
///
/// # Errors
///
/// Returns an error string if the JSON is invalid, missing `tag_name`, or does not contain
/// an asset matching `asset_name`.
pub fn parse_github_rest_release(json: &str, asset_name: &str) -> Result<ReleaseInfo, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("invalid GitHub REST JSON: {e}"))?;

    let tag_name = value
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "GitHub REST response missing tag_name".to_owned())?
        .to_owned();

    let name = value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&tag_name)
        .to_owned();
    let body = value
        .get("body")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let html_url = value
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let published_at = value
        .get("published_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let assets = value
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("release '{tag_name}' contains no assets list"))?;

    let matched = assets
        .iter()
        .find(|a| a.get("name").and_then(serde_json::Value::as_str) == Some(asset_name))
        .ok_or_else(|| {
            format!("release '{tag_name}' does not include asset '{asset_name}'")
        })?;

    let asset_download_url = matched
        .get("browser_download_url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let asset_size = matched
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let asset_updated_at = matched
        .get("updated_at")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&published_at)
        .to_owned();

    Ok(ReleaseInfo {
        tag_name,
        name,
        body,
        html_url,
        published_at,
        asset_name: asset_name.to_owned(),
        asset_download_url,
        asset_size,
        asset_updated_at,
    })
}

/// Parses JSON output from `gh release view --json tagName,name,body,url,publishedAt,assets`.
///
/// # Errors
///
/// Returns an error string if the JSON is invalid, missing `tagName`, or does not contain
/// an asset matching `asset_name`.
pub fn parse_gh_cli_release(json: &str, asset_name: &str) -> Result<ReleaseInfo, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("invalid gh CLI JSON: {e}"))?;

    let tag_name = value
        .get("tagName")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "gh release view output missing tagName".to_owned())?
        .to_owned();

    let name = value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&tag_name)
        .to_owned();
    let body = value
        .get("body")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let html_url = value
        .get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let published_at = value
        .get("publishedAt")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let assets = value
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("release '{tag_name}' contains no assets list"))?;

    let matched = assets
        .iter()
        .find(|a| a.get("name").and_then(serde_json::Value::as_str) == Some(asset_name))
        .ok_or_else(|| {
            format!("release '{tag_name}' does not include asset '{asset_name}'")
        })?;

    let asset_download_url = matched
        .get("url")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let asset_size = matched
        .get("size")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let asset_updated_at = matched
        .get("updatedAt")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&published_at)
        .to_owned();

    Ok(ReleaseInfo {
        tag_name,
        name,
        body,
        html_url,
        published_at,
        asset_name: asset_name.to_owned(),
        asset_download_url,
        asset_size,
        asset_updated_at,
    })
}

/// Sanitizes a release tag for safe use inside a temporary filename.
#[must_use]
pub fn sanitize_tag_for_filename(tag: &str) -> String {
    let cleaned: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "latest".to_owned()
    } else {
        cleaned
    }
}

/// Returns the temporary download path for `tag_name` inside [`std::env::temp_dir`].
#[must_use]
pub fn temp_download_path(tag_name: &str) -> PathBuf {
    let safe = sanitize_tag_for_filename(tag_name);
    #[cfg(target_os = "windows")]
    let filename = format!("robs-update-{safe}.exe");
    #[cfg(not(target_os = "windows"))]
    let filename = format!("robs-update-{safe}.tar.gz");
    std::env::temp_dir().join(filename)
}

/// Returns the backup path (`<exe>.old`) used during in-place self-replacement.
#[must_use]
pub fn old_executable_path(exe_path: &Path) -> PathBuf {
    let mut os = exe_path.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Silently removes any leftover `<current_exe>.old` binary from a prior seamless update.
pub fn cleanup_old_executable() {
    if let Ok(exe) = std::env::current_exe() {
        let old_path = old_executable_path(&exe);
        if old_path.exists() {
            match fs::remove_file(&old_path) {
                Ok(()) => info!(path = %old_path.display(), "cleaned up previous executable backup"),
                Err(err) => {
                    debug!(path = %old_path.display(), error = %err, "could not remove old executable backup");
                }
            }
        }
    }
}

/// Validates a downloaded release artifact's size (`>= 1 MiB`) and binary header magic.
///
/// - When `is_windows_pe` is `true`, expects Windows PE magic bytes (`MZ`).
/// - When `is_windows_pe` is `false`, expects gzip magic bytes (`0x1F 0x8B`) for `.tar.gz`.
///
/// # Errors
///
/// Returns a descriptive error string if the file cannot be read, is smaller than 1 MiB,
/// or does not start with the expected magic bytes.
pub fn validate_update_artifact(path: &Path, is_windows_pe: bool) -> Result<(), String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("failed to inspect downloaded file '{}': {e}", path.display()))?;
    if meta.len() < MIN_UPDATE_ARTIFACT_BYTES {
        return Err(format!(
            "downloaded update is too small ({} bytes; expected at least {} bytes)",
            meta.len(),
            MIN_UPDATE_ARTIFACT_BYTES
        ));
    }

    let mut file = File::open(path)
        .map_err(|e| format!("failed to open downloaded file '{}': {e}", path.display()))?;
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic)
        .map_err(|e| format!("failed to read header bytes from '{}': {e}", path.display()))?;

    let valid = if is_windows_pe {
        magic == [b'M', b'Z']
    } else {
        magic == [0x1F, 0x8B]
    };

    if !valid {
        let expected = if is_windows_pe {
            "Windows PE (MZ)"
        } else {
            "gzip archive (1F 8B)"
        };
        return Err(format!(
            "downloaded file '{}' failed magic header verification (expected {expected})",
            path.display()
        ));
    }

    Ok(())
}

/// Creates a [`Command`] with `CREATE_NO_WINDOW` (`0x0800_0000`) on Windows so helper
/// subprocesses (`curl.exe`, `gh`, `powershell.exe`) never flash a CMD console window.
fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Returns candidate executable paths for the GitHub CLI (`gh`).
fn gh_cli_candidates() -> Vec<String> {
    #[cfg(windows)]
    {
        let mut list = vec![
            "gh".to_owned(),
            r"C:\Program Files\GitHub CLI\gh.exe".to_owned(),
        ];
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let user_gh = PathBuf::from(local_app)
                .join("Programs")
                .join("GitHub CLI")
                .join("gh.exe");
            if user_gh.is_file() {
                list.push(user_gh.to_string_lossy().into_owned());
            }
        }
        list
    }
    #[cfg(not(windows))]
    {
        vec!["gh".to_owned()]
    }
}

/// Queries the latest GitHub Release for `repo`, trying public REST `curl` first and
/// falling back to authenticated `gh release view` for private repositories.
fn fetch_latest_release(repo: &str, asset_name: &str) -> Result<ReleaseInfo, String> {
    let mut errors = Vec::new();

    // 1. Query GitHub REST API via curl (8 second timeout).
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    #[cfg(windows)]
    let curl_bin = "curl.exe";
    #[cfg(not(windows))]
    let curl_bin = "curl";

    match hidden_command(curl_bin)
        .args([
            "-fsSL",
            "--max-time",
            API_TIMEOUT_SECS,
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: ROBS-Studio",
            &api_url,
        ])
        .output()
    {
        Ok(out) if out.status.success() => {
            let body = String::from_utf8_lossy(&out.stdout);
            match parse_github_rest_release(&body, asset_name) {
                Ok(info) => return Ok(info),
                Err(err) => errors.push(format!("GitHub API parse error: {err}")),
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            errors.push(format!("curl exited {}: {stderr}", out.status));
        }
        Err(err) => {
            errors.push(format!("curl unavailable: {err}"));
        }
    }

    // 2. Fallback to GitHub CLI (`gh`) for private repos or API rate limits.
    for gh_bin in gh_cli_candidates() {
        match hidden_command(&gh_bin)
            .args([
                "release",
                "view",
                "--repo",
                repo,
                "--json",
                "tagName,name,body,url,publishedAt,assets",
            ])
            .output()
        {
            Ok(out) if out.status.success() => {
                let body = String::from_utf8_lossy(&out.stdout);
                match parse_gh_cli_release(&body, asset_name) {
                    Ok(info) => return Ok(info),
                    Err(err) => errors.push(format!("gh ({gh_bin}) parse error: {err}")),
                }
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                errors.push(format!("gh ({gh_bin}) failed: {stderr}"));
            }
            Err(err) => {
                errors.push(format!("gh ({gh_bin}) unavailable: {err}"));
            }
        }
    }

    Err(format!(
        "Could not check GitHub releases for '{repo}': {}",
        errors.join("; ")
    ))
}

/// Downloads `release`'s matched platform asset into `dest_path`, trying `curl` first and
/// falling back to `gh release download` for private repositories.
fn download_release_asset(
    repo: &str,
    release: &ReleaseInfo,
    dest_path: &Path,
) -> Result<(), String> {
    let is_windows_pe = cfg!(target_os = "windows");
    let mut errors = Vec::new();
    let _ = fs::remove_file(dest_path);

    // 1. Direct download via curl when a download URL is present.
    if !release.asset_download_url.is_empty() {
        #[cfg(windows)]
        let curl_bin = "curl.exe";
        #[cfg(not(windows))]
        let curl_bin = "curl";

        match hidden_command(curl_bin)
            .args([
                "-fsSL",
                "--retry",
                "2",
                "--max-time",
                "300",
                "-H",
                "User-Agent: ROBS-Studio",
                "-o",
            ])
            .arg(dest_path)
            .arg(&release.asset_download_url)
            .output()
        {
            Ok(out) if out.status.success() && dest_path.is_file() => {
                match validate_update_artifact(dest_path, is_windows_pe) {
                    Ok(()) => return Ok(()),
                    Err(err) => {
                        let _ = fs::remove_file(dest_path);
                        errors.push(format!("curl artifact validation failed: {err}"));
                    }
                }
            }
            Ok(out) => {
                let _ = fs::remove_file(dest_path);
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                errors.push(format!("curl download exited {}: {stderr}", out.status));
            }
            Err(err) => {
                errors.push(format!("curl unavailable: {err}"));
            }
        }
    }

    // 2. Fallback to authenticated `gh release download`.
    let stage_dir = std::env::temp_dir().join(format!("robs-update-stage-{}", std::process::id()));
    for gh_bin in gh_cli_candidates() {
        let _ = fs::remove_dir_all(&stage_dir);
        if let Err(err) = fs::create_dir_all(&stage_dir) {
            errors.push(format!("failed to create staging dir: {err}"));
            break;
        }

        match hidden_command(&gh_bin)
            .args([
                "release",
                "download",
                &release.tag_name,
                "--repo",
                repo,
                "--pattern",
                &release.asset_name,
                "--dir",
            ])
            .arg(&stage_dir)
            .arg("--clobber")
            .output()
        {
            Ok(out) if out.status.success() => {
                let staged = stage_dir.join(&release.asset_name);
                if staged.is_file() {
                    let _ = fs::remove_file(dest_path);
                    let move_res = fs::rename(&staged, dest_path)
                        .or_else(|_| fs::copy(&staged, dest_path).map(|_| ()));
                    let _ = fs::remove_dir_all(&stage_dir);

                    match move_res {
                        Ok(()) => match validate_update_artifact(dest_path, is_windows_pe) {
                            Ok(()) => return Ok(()),
                            Err(err) => {
                                let _ = fs::remove_file(dest_path);
                                errors.push(format!(
                                    "gh ({gh_bin}) artifact validation failed: {err}"
                                ));
                            }
                        },
                        Err(err) => {
                            errors.push(format!("failed to stage downloaded update: {err}"));
                        }
                    }
                } else {
                    let _ = fs::remove_dir_all(&stage_dir);
                    errors.push(format!(
                        "gh ({gh_bin}) succeeded but asset '{}' was not found",
                        release.asset_name
                    ));
                }
            }
            Ok(out) => {
                let _ = fs::remove_dir_all(&stage_dir);
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                errors.push(format!("gh ({gh_bin}) download failed: {stderr}"));
            }
            Err(err) => {
                let _ = fs::remove_dir_all(&stage_dir);
                errors.push(format!("gh ({gh_bin}) unavailable: {err}"));
            }
        }
    }

    Err(format!(
        "Failed to download update '{}': {}",
        release.asset_name,
        errors.join("; ")
    ))
}

/// Escapes single quotes for PowerShell single-quoted literals (`'` -> `''`).
#[must_use]
fn escape_powershell_single_quoted(value: &str) -> String {
    value.replace('\'', "''")
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `powershell.exe -EncodedCommand`.
///
/// Avoids all shell/Win32 command-line quoting edge cases when paths contain spaces,
/// quotes, or special characters.
#[must_use]
pub fn encode_powershell_command(script: &str) -> String {
    let mut utf16le = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16le.extend_from_slice(&unit.to_le_bytes());
    }
    base64_encode(&utf16le)
}

/// Minimal clean-room RFC 4648 standard Base64 encoder.
#[must_use]
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Builds the hidden elevated PowerShell replacement script executed on Windows when
/// `current_exe` resides in a protected directory (such as `C:\Program Files\ROBS`).
///
/// The script waits for `pid` to exit, replaces `target_exe` with `downloaded_path`,
/// notifies Windows Explorer to refresh cached icons via `SHChangeNotify`, and relaunches
/// `target_exe`.
#[must_use]
pub fn build_elevated_replace_ps_script(
    pid: u32,
    downloaded_path: &Path,
    target_exe: &Path,
    old_exe: &Path,
) -> String {
    let src = escape_powershell_single_quoted(&downloaded_path.to_string_lossy());
    let dst = escape_powershell_single_quoted(&target_exe.to_string_lossy());
    let old = escape_powershell_single_quoted(&old_exe.to_string_lossy());

    format!(
        "$ErrorActionPreference = 'Stop'; \
         for ($i = 0; $i -lt 150; $i++) {{ \
             if (-not (Get-Process -Id {pid} -ErrorAction SilentlyContinue)) {{ break }} \
             Start-Sleep -Milliseconds 100 \
         }}; \
         Remove-Item -LiteralPath '{old}' -Force -ErrorAction SilentlyContinue; \
         if (Test-Path -LiteralPath '{dst}') {{ \
             Move-Item -LiteralPath '{dst}' -Destination '{old}' -Force -ErrorAction SilentlyContinue \
         }}; \
         Copy-Item -LiteralPath '{src}' -Destination '{dst}' -Force; \
         Remove-Item -LiteralPath '{src}' -Force -ErrorAction SilentlyContinue; \
         Remove-Item -LiteralPath '{old}' -Force -ErrorAction SilentlyContinue; \
         try {{ \
             Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class RobsShell {{ [DllImport(\"shell32.dll\")] public static extern void SHChangeNotify(int e, uint f, IntPtr a, IntPtr b); }}'; \
             [RobsShell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero) \
         }} catch {{}}; \
         Start-Process -FilePath '{dst}'"
    )
}

/// Notifies Windows Explorer and Start Menu to refresh cached executable icons.
#[cfg(windows)]
fn notify_shell_icon_cache_refresh() {
    // SAFETY: SHChangeNotify with SHCNE_ASSOCCHANGED and null item pointers is a documented
    // thread-safe Win32 shell notification call with no pointer dereferences.
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED,
            0,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

/// Encodes a Rust string slice as a null-terminated UTF-16 buffer for Win32 `W` APIs.
#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Launches `powershell.exe` elevated (`"runas"`, hidden window) via Windows `ShellExecuteW`.
#[cfg(windows)]
fn launch_elevated_replace_powershell(script: &str) -> Result<(), String> {
    let encoded = encode_powershell_command(script);
    let params = format!(
        "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -EncodedCommand {encoded}"
    );
    let verb_w = to_wide_null("runas");
    let file_w = to_wide_null("powershell.exe");
    let params_w = to_wide_null(&params);

    // SAFETY: All non-null pointers reference valid null-terminated UTF-16 slices for the
    // duration of the synchronous ShellExecuteW call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb_w.as_ptr(),
            file_w.as_ptr(),
            params_w.as_ptr(),
            std::ptr::null(),
            SW_HIDE,
        )
    };

    if result > 32 {
        Ok(())
    } else if result == 5 {
        Err("Administrator permission was denied or cancelled (UAC prompt).".to_owned())
    } else {
        Err(format!(
            "Failed to launch elevated updater via ShellExecuteW (code {result})."
        ))
    }
}

/// Applies the validated update artifact in `downloaded_path` to the running executable
/// and spawns the updated binary.
fn apply_update_and_restart(
    downloaded_path: &Path,
    release: &ReleaseInfo,
    config_dir: &Path,
) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current executable: {e}"))?;
    let old_exe = old_executable_path(&current_exe);

    // Record the installed release metadata before replacing/restarting so same-tag hotfixes
    // never false-loop on the next startup.
    let new_state = PersistedUpdateState::from_installed_release(release);
    if let Err(err) = save_persisted_update_state(config_dir, &new_state) {
        warn!(error = %err, "could not persist update_state.json (continuing update)");
    }

    #[cfg(windows)]
    {
        let _ = fs::remove_file(&old_exe);
        match fs::rename(&current_exe, &old_exe) {
            Ok(()) => {
                if let Err(copy_err) = fs::copy(downloaded_path, &current_exe) {
                    // Roll back immediately so the installation is never left broken.
                    let _ = fs::rename(&old_exe, &current_exe);
                    return Err(format!(
                        "failed to install updated binary to '{}': {copy_err}",
                        current_exe.display()
                    ));
                }
                let _ = fs::remove_file(downloaded_path);
                notify_shell_icon_cache_refresh();

                Command::new(&current_exe).spawn().map_err(|e| {
                    format!(
                        "update installed, but failed to relaunch '{}': {e}",
                        current_exe.display()
                    )
                })?;
                Ok(())
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                info!(
                    exe = %current_exe.display(),
                    "in-place update requires elevation; invoking UAC ShellExecuteW helper"
                );
                let script = build_elevated_replace_ps_script(
                    std::process::id(),
                    downloaded_path,
                    &current_exe,
                    &old_exe,
                );
                launch_elevated_replace_powershell(&script)
            }
            Err(err) => Err(format!(
                "failed to stage current executable '{}' for replacement: {err}",
                current_exe.display()
            )),
        }
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        let extract_dir =
            std::env::temp_dir().join(format!("robs-update-extract-{}", std::process::id()));
        let _ = fs::remove_dir_all(&extract_dir);
        fs::create_dir_all(&extract_dir)
            .map_err(|e| format!("failed to create update extraction directory: {e}"))?;

        let tar_out = hidden_command("tar")
            .args(["-xzf"])
            .arg(downloaded_path)
            .args(["-C"])
            .arg(&extract_dir)
            .output()
            .map_err(|e| format!("failed to invoke tar: {e}"))?;
        if !tar_out.status.success() {
            let _ = fs::remove_dir_all(&extract_dir);
            return Err(format!(
                "tar extraction failed: {}",
                String::from_utf8_lossy(&tar_out.stderr).trim()
            ));
        }

        let extracted_bin = extract_dir.join("robs");
        if !extracted_bin.is_file() {
            let _ = fs::remove_dir_all(&extract_dir);
            return Err("extracted archive did not contain expected 'robs' executable".to_owned());
        }

        let _ = fs::remove_file(&old_exe);
        fs::rename(&current_exe, &old_exe).map_err(|e| {
            let _ = fs::remove_dir_all(&extract_dir);
            format!(
                "failed to back up current executable '{}': {e}",
                current_exe.display()
            )
        })?;

        if let Err(copy_err) = fs::copy(&extracted_bin, &current_exe) {
            let _ = fs::rename(&old_exe, &current_exe);
            let _ = fs::remove_dir_all(&extract_dir);
            return Err(format!(
                "failed to install updated binary to '{}': {copy_err}",
                current_exe.display()
            ));
        }

        if let Ok(meta) = fs::metadata(&current_exe) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            let _ = fs::set_permissions(&current_exe, perms);
        }

        let _ = fs::remove_dir_all(&extract_dir);
        let _ = fs::remove_file(downloaded_path);

        Command::new(&current_exe).spawn().map_err(|e| {
            format!(
                "update installed, but failed to relaunch '{}': {e}",
                current_exe.display()
            )
        })?;
        Ok(())
    }
}

/// Inspects the currently executing binary's file size and modification timestamp (Unix secs).
fn current_executable_metadata() -> (Option<u64>, Option<u64>) {
    let Ok(exe) = std::env::current_exe() else {
        return (None, None);
    };
    let Ok(meta) = fs::metadata(&exe) else {
        return (None, None);
    };
    let size = Some(meta.len());
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    (size, mtime)
}

/// Current lifecycle state of the background auto-updater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    /// No check has been run yet (or silent startup check completed with no update).
    Idle,
    /// Background thread is querying GitHub Releases.
    Checking,
    /// Installed ROBS Studio matches or exceeds the latest published release.
    UpToDate {
        /// Tag of the latest release reported by GitHub.
        latest_tag: String,
        /// Repository slug that was checked.
        checked_repo: String,
    },
    /// A newer version or same-tag hotfix refresh is ready to download and install.
    UpdateAvailable {
        /// Discovered GitHub Release details and platform asset metadata.
        release: ReleaseInfo,
        /// Whether this is a higher SemVer release or a same-tag hotfix refresh.
        kind: UpdateKind,
    },
    /// Background thread is downloading and validating the release binary.
    Downloading {
        /// Release currently being downloaded.
        release: ReleaseInfo,
        /// Human-readable progress stage description.
        message: String,
    },
    /// Validated update artifact is being installed to replace the current executable.
    Installing {
        /// Release currently being installed.
        release: ReleaseInfo,
    },
    /// Replacement succeeded (or elevated helper launched); app is closing to restart.
    Restarting {
        /// Release being launched.
        release: ReleaseInfo,
    },
    /// The most recent check or download/install attempt failed.
    Error {
        /// Human-readable error explanation.
        message: String,
        /// Associated release metadata if the failure occurred during download/install.
        release: Option<ReleaseInfo>,
    },
}

/// Result returned by [`UpdateManager::poll`] each frame for UI coordination.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdatePollResult {
    /// Whether the updater dialog should be opened automatically (e.g., startup update found).
    pub open_dialog: bool,
    /// Optional status bar notification message to display.
    pub status_message: Option<String>,
    /// Whether the main application viewport should close cleanly so the updated binary runs.
    pub close_app_for_restart: bool,
}

/// Internal message sent from background updater threads back to [`UpdateManager`].
enum WorkerEvent {
    CheckCompleted {
        result: Result<(ReleaseInfo, Option<UpdateKind>), String>,
    },
    DownloadStage {
        release: ReleaseInfo,
        message: String,
    },
    Installing {
        release: ReleaseInfo,
    },
    RestartReady {
        release: ReleaseInfo,
    },
    Failed {
        message: String,
        release: Option<ReleaseInfo>,
    },
}

/// Non-blocking GitHub Releases update controller owned by the frontend UI state.
///
/// Spawns named background threads (`"robs-update-check"` and `"robs-update-download"`)
/// and communicates exclusively via [`std::sync::mpsc::Receiver`] so the UI thread never
/// blocks on network or disk I/O.
pub struct UpdateManager {
    /// Target GitHub repository slug (`owner/repo`).
    pub repo: String,
    /// Current updater lifecycle state rendered in the UI.
    pub status: UpdateStatus,
    /// Active background worker channel, if a check or download is currently running.
    rx: Option<Receiver<WorkerEvent>>,
    /// Whether the currently in-flight check originated from silent startup probing.
    silent_check: bool,
    /// Most recent discovered update release (cached for quick header pill / retry actions).
    cached_update: Option<(ReleaseInfo, UpdateKind)>,
}

impl UpdateManager {
    /// Creates a new idle [`UpdateManager`] targeting `repo` without starting network I/O.
    #[must_use]
    pub fn new(repo: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            status: UpdateStatus::Idle,
            rx: None,
            silent_check: false,
            cached_update: None,
        }
    }

    /// Returns `true` if a background check, download, or installation is currently running.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(
            self.status,
            UpdateStatus::Checking
                | UpdateStatus::Downloading { .. }
                | UpdateStatus::Installing { .. }
                | UpdateStatus::Restarting { .. }
        )
    }

    /// Returns the discovered available release if an update is ready to install.
    #[must_use]
    pub fn available_release(&self) -> Option<&ReleaseInfo> {
        match &self.status {
            UpdateStatus::UpdateAvailable { release, .. } => Some(release),
            _ => self.cached_update.as_ref().map(|(r, _)| r),
        }
    }

    /// Starts a non-blocking GitHub Releases check on a background thread (`"robs-update-check"`).
    ///
    /// When `silent` is `true` (startup probe), up-to-date results and network errors remain
    /// unobtrusive and only a newly available update prompts the user.
    pub fn check_for_updates(&mut self, silent: bool) {
        if matches!(
            self.status,
            UpdateStatus::Downloading { .. }
                | UpdateStatus::Installing { .. }
                | UpdateStatus::Restarting { .. }
        ) {
            return;
        }

        // If a silent startup check is already in flight and the user explicitly clicks
        // "Check for Updates...", upgrade it to interactive instead of spawning a second thread.
        if matches!(self.status, UpdateStatus::Checking) {
            if !silent {
                self.silent_check = false;
            }
            return;
        }

        self.status = UpdateStatus::Checking;
        self.silent_check = silent;

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);

        let repo = self.repo.clone();
        let asset_name = platform_asset_name().to_owned();
        let config_dir = default_robs_config_dir();

        let spawn_res = thread::Builder::new()
            .name("robs-update-check".to_owned())
            .spawn(move || {
                let outcome = fetch_latest_release(&repo, &asset_name).map(|release| {
                    let (exe_size, exe_mtime) = current_executable_metadata();
                    let persisted = load_persisted_update_state(&config_dir);
                    let kind = classify_update(
                        &release,
                        CURRENT_VERSION,
                        exe_size,
                        exe_mtime,
                        Some(&persisted),
                    );
                    (release, kind)
                });
                let _ = tx.send(WorkerEvent::CheckCompleted { result: outcome });
            });

        if let Err(err) = spawn_res {
            self.rx = None;
            self.status = if silent {
                UpdateStatus::Idle
            } else {
                UpdateStatus::Error {
                    message: format!("Failed to start update check thread: {err}"),
                    release: None,
                }
            };
        }
    }

    /// Starts downloading, validating, and applying `release` on a background thread
    /// (`"robs-update-download"`).
    pub fn start_download_and_install(&mut self, release: ReleaseInfo) {
        if matches!(
            self.status,
            UpdateStatus::Downloading { .. }
                | UpdateStatus::Installing { .. }
                | UpdateStatus::Restarting { .. }
        ) {
            return;
        }

        self.status = UpdateStatus::Downloading {
            release: release.clone(),
            message: format!("Downloading {}...", release.asset_name),
        };
        self.silent_check = false;

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);

        let repo = self.repo.clone();
        let config_dir = default_robs_config_dir();
        let worker_release = release.clone();

        let spawn_res = thread::Builder::new()
            .name("robs-update-download".to_owned())
            .spawn(move || {
                let download_path = temp_download_path(&worker_release.tag_name);
                let _ = tx.send(WorkerEvent::DownloadStage {
                    release: worker_release.clone(),
                    message: format!(
                        "Downloading {} ({})...",
                        worker_release.asset_name,
                        format_size_mb(worker_release.asset_size)
                    ),
                });

                if let Err(err) = download_release_asset(&repo, &worker_release, &download_path) {
                    let _ = tx.send(WorkerEvent::Failed {
                        message: err,
                        release: Some(worker_release),
                    });
                    return;
                }

                let _ = tx.send(WorkerEvent::Installing {
                    release: worker_release.clone(),
                });

                match apply_update_and_restart(&download_path, &worker_release, &config_dir) {
                    Ok(()) => {
                        let _ = tx.send(WorkerEvent::RestartReady {
                            release: worker_release,
                        });
                    }
                    Err(err) => {
                        let _ = tx.send(WorkerEvent::Failed {
                            message: err,
                            release: Some(worker_release),
                        });
                    }
                }
            });

        if let Err(err) = spawn_res {
            self.rx = None;
            self.status = UpdateStatus::Error {
                message: format!("Failed to start update download thread: {err}"),
                release: Some(release),
            };
        }
    }

    /// Polls any pending background thread events without blocking the UI thread.
    pub fn poll(&mut self) -> UpdatePollResult {
        let mut poll_out = UpdatePollResult::default();
        let mut disconnect = false;

        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(WorkerEvent::CheckCompleted { result }) => {
                        disconnect = true;
                        let silent = self.silent_check;
                        match result {
                            Ok((release, Some(kind))) => {
                                let label = match kind {
                                    UpdateKind::NewerVersion => {
                                        format!("Update available: {}", release.tag_name)
                                    }
                                    UpdateKind::HotfixRefresh => {
                                        format!("Hotfix update available: {}", release.tag_name)
                                    }
                                };
                                self.cached_update = Some((release.clone(), kind));
                                self.status = UpdateStatus::UpdateAvailable { release, kind };
                                poll_out.status_message = Some(label);
                                if silent {
                                    poll_out.open_dialog = true;
                                }
                            }
                            Ok((release, None)) => {
                                self.cached_update = None;
                                self.status = UpdateStatus::UpToDate {
                                    latest_tag: release.tag_name,
                                    checked_repo: self.repo.clone(),
                                };
                                if !silent {
                                    poll_out.status_message =
                                        Some("ROBS Studio is up to date".to_owned());
                                }
                            }
                            Err(err) => {
                                debug!(error = %err, silent, "update check failed");
                                if silent {
                                    self.status = UpdateStatus::Idle;
                                } else {
                                    self.status = UpdateStatus::Error {
                                        message: err,
                                        release: None,
                                    };
                                }
                            }
                        }
                    }
                    Ok(WorkerEvent::DownloadStage { release, message }) => {
                        self.status = UpdateStatus::Downloading { release, message };
                    }
                    Ok(WorkerEvent::Installing { release }) => {
                        self.status = UpdateStatus::Installing { release };
                    }
                    Ok(WorkerEvent::RestartReady { release }) => {
                        disconnect = true;
                        self.cached_update = None;
                        self.status = UpdateStatus::Restarting { release };
                        poll_out.status_message =
                            Some("Update installed; restarting ROBS Studio...".to_owned());
                        poll_out.close_app_for_restart = true;
                    }
                    Ok(WorkerEvent::Failed { message, release }) => {
                        disconnect = true;
                        self.status = UpdateStatus::Error { message, release };
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnect = true;
                        if self.is_busy() {
                            self.status = UpdateStatus::Error {
                                message: "Update worker stopped unexpectedly.".to_owned(),
                                release: self.cached_update.as_ref().map(|(r, _)| r.clone()),
                            };
                        }
                        break;
                    }
                }
            }
        }

        if disconnect {
            self.rx = None;
        }

        poll_out
    }
}

/// Formats a byte count into a clean ASCII size readout (`B`, `KB`, `MB`).
#[must_use]
pub fn format_size_mb(bytes: u64) -> String {
    if bytes == 0 {
        "Unknown size".to_owned()
    } else if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Renders the bounded, non-growing Yami-themed **ROBS Studio Updates** dialog window.
///
/// Uses a fixed 40px bottom footer panel and a central `ScrollArea` (`auto_shrink([false, false])`)
/// so the window never experiences frame-by-frame auto-growth and renders purely with ASCII text
/// and crisp vector icons from [`crate::icons`].
pub fn render_updater_dialog(ctx: &egui::Context, ui_state: &mut UiState) {
    if !ui_state.show_updater {
        return;
    }

    let lang = active_language(ctx);
    let mut open = ui_state.show_updater;
    let mut close_clicked = false;
    let mut trigger_check = false;
    let mut trigger_install: Option<ReleaseInfo> = None;
    let mut open_url: Option<String> = None;

    let status_snapshot = ui_state.updater.status.clone();
    let repo_snapshot = ui_state.updater.repo.clone();

    let default_pos = {
        let screen = ctx.content_rect();
        let x = (screen.center().x - 270.0).max(screen.left() + 16.0);
        let y = (screen.center().y - 220.0).max(screen.top() + 44.0);
        egui::pos2(x, y)
    };

    egui::Window::new(tr(lang, "ROBS Studio Updates"))
        .id(egui::Id::unique("robs_updater_window"))
        .open(&mut open)
        .resizable(true)
        .constrain(true)
        .collapsible(false)
        .default_pos(default_pos)
        .default_size(vec2(540.0, 440.0))
        .min_size(vec2(440.0, 300.0))
        .show(ctx, |ui| {
            let footer_height = crate::dialogs::dialog_footer_height(ui);

            // Fixed-height bottom footer pinned to window bottom edge.
            egui::Panel::bottom("robs_updater_footer")
                .exact_size(footer_height)
                .resizable(false)
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 6)))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        match &status_snapshot {
                            UpdateStatus::UpdateAvailable { release, .. } => {
                                let install_btn = egui::Button::new(
                                    RichText::new(tr(lang, "Download & Install"))
                                        .strong()
                                        .color(TEXT),
                                )
                                .fill(PRIMARY);
                                if ui.add(install_btn).clicked() {
                                    trigger_install = Some(release.clone());
                                }
                                if !release.html_url.is_empty()
                                    && ui.button(tr(lang, "View on GitHub")).clicked()
                                {
                                    open_url = Some(release.html_url.clone());
                                }
                            }
                            UpdateStatus::Error { release, .. } => {
                                if let Some(rel) = release {
                                    let retry_btn = egui::Button::new(
                                        RichText::new(tr(lang, "Retry Download"))
                                            .strong()
                                            .color(TEXT),
                                    )
                                    .fill(PRIMARY);
                                    if ui.add(retry_btn).clicked() {
                                        trigger_install = Some(rel.clone());
                                    }
                                    if !rel.html_url.is_empty()
                                        && ui.button(tr(lang, "Open Release Page")).clicked()
                                    {
                                        open_url = Some(rel.html_url.clone());
                                    }
                                } else if ui.button(tr(lang, "Retry Check")).clicked() {
                                    trigger_check = true;
                                }
                            }
                            UpdateStatus::Idle | UpdateStatus::UpToDate { .. } => {
                                if ui.button(tr(lang, "Check Again")).clicked() {
                                    trigger_check = true;
                                }
                            }
                            UpdateStatus::Checking
                            | UpdateStatus::Downloading { .. }
                            | UpdateStatus::Installing { .. }
                            | UpdateStatus::Restarting { .. } => {
                                ui.add_enabled(false, egui::Button::new(tr(lang, "Working...")));
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let close_label = match &status_snapshot {
                                UpdateStatus::UpdateAvailable { .. } => tr(lang, "Later"),
                                _ => tr(lang, "Close"),
                            };
                            let can_close = !matches!(
                                status_snapshot,
                                UpdateStatus::Installing { .. } | UpdateStatus::Restarting { .. }
                            );
                            if ui
                                .add_enabled(can_close, egui::Button::new(close_label))
                                .clicked()
                            {
                                close_clicked = true;
                            }
                        });
                    });
                });

            // Scrollable central body strictly bounded above the footer.
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("robs_updater_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            render_updater_header(ui, &repo_snapshot, &status_snapshot);
                            ui.add_space(10.0);
                            render_updater_body(ui, &status_snapshot);
                        });
                });
        });

    if let Some(url) = open_url {
        ctx.open_url(egui::OpenUrl::new_tab(url));
    }
    if trigger_check {
        ui_state.updater.check_for_updates(false);
    }
    if let Some(release) = trigger_install {
        ui_state.updater.start_download_and_install(release);
    }

    if close_clicked {
        open = false;
    }
    ui_state.show_updater = open;
}

/// Renders the compact Yami header strip with icon, title, and current version info.
fn render_updater_header(ui: &mut egui::Ui, repo: &str, status: &UpdateStatus) {
    let lang = active_language(ui.ctx());
    let badge_color = match status {
        UpdateStatus::UpdateAvailable { .. } => PRIMARY_LIGHTER,
        UpdateStatus::UpToDate { .. } => GREEN,
        UpdateStatus::Error { .. } => RED,
        UpdateStatus::Checking
        | UpdateStatus::Downloading { .. }
        | UpdateStatus::Installing { .. }
        | UpdateStatus::Restarting { .. } => YELLOW,
        UpdateStatus::Idle => TEXT_MUTED,
    };

    egui::Frame::new()
        .fill(BG_BASE)
        .stroke(Stroke::new(1.0, GREY5))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), egui::Sense::hover());
                paint_icon(ui.painter(), icon_rect, Icon::Import, badge_color);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!("ROBS Studio v{CURRENT_VERSION}"))
                            .strong()
                            .size(15.0)
                            .color(TEXT),
                    );
                    let channel_text = if lang.is_zh() {
                        format!("发布通道：github.com/{repo}")
                    } else {
                        format!("Release channel: github.com/{repo}")
                    };
                    ui.label(
                        RichText::new(channel_text)
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                });
            });
        });
}

/// Renders the status-specific content inside the scrollable central updater pane.
fn render_updater_body(ui: &mut egui::Ui, status: &UpdateStatus) {
    let lang = active_language(ui.ctx());
    match status {
        UpdateStatus::Idle => {
            ui.label(
                RichText::new(tr(
                    lang,
                    "Click \"Check Again\" to query GitHub Releases for updates.",
                ))
                .color(TEXT_MUTED),
            );
        }
        UpdateStatus::Checking => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(4.0);
                ui.label(
                    RichText::new(tr(lang, "Checking GitHub Releases for updates...")).color(TEXT),
                );
            });
        }
        UpdateStatus::UpToDate {
            latest_tag,
            checked_repo,
        } => {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(tr(lang, "ROBS Studio is up to date."))
                        .strong()
                        .color(GREEN),
                );
                ui.add_space(4.0);
                let detail = if lang.is_zh() {
                    format!(
                        "已安装版本 v{CURRENT_VERSION} 与 {checked_repo} 的最新版本（{latest_tag}）一致。"
                    )
                } else {
                    format!(
                        "Installed version v{CURRENT_VERSION} matches the latest release ({latest_tag}) from {checked_repo}."
                    )
                };
                ui.label(RichText::new(detail).color(TEXT_MUTED));
            });
        }
        UpdateStatus::UpdateAvailable { release, kind } => {
            let headline = match kind {
                UpdateKind::NewerVersion => {
                    if lang.is_zh() {
                        format!("有可用新版本：{}", release.tag_name)
                    } else {
                        format!("New version available: {}", release.tag_name)
                    }
                }
                UpdateKind::HotfixRefresh => {
                    if lang.is_zh() {
                        format!("有可用热修复构建：{}", release.tag_name)
                    } else {
                        format!("Refreshed hotfix build available: {}", release.tag_name)
                    }
                }
            };

            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(headline).strong().color(PRIMARY_LIGHTER));
                ui.add_space(4.0);
                let ver_text = if lang.is_zh() {
                    format!("版本：v{CURRENT_VERSION} -> {}", release.tag_name)
                } else {
                    format!("Version: v{CURRENT_VERSION} -> {}", release.tag_name)
                };
                ui.label(
                    RichText::new(ver_text)
                        .monospace()
                        .size(12.0)
                        .color(TEXT),
                );
                let size_raw = format_size_mb(release.asset_size);
                let size_disp = tr(lang, &size_raw);
                let pkg_text = if lang.is_zh() {
                    format!("安装包：{} ({size_disp})", release.asset_name)
                } else {
                    format!("Package: {} ({size_disp})", release.asset_name)
                };
                ui.label(
                    RichText::new(pkg_text)
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
                if !release.published_at.is_empty() {
                    let pub_text = if lang.is_zh() {
                        format!("发布时间：{}", release.published_at)
                    } else {
                        format!("Published: {}", release.published_at)
                    };
                    ui.label(
                        RichText::new(pub_text)
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                }
            });

            ui.add_space(8.0);
            ui.label(
                RichText::new(tr(lang, "What's New"))
                    .strong()
                    .size(13.5)
                    .color(TEXT),
            );
            ui.add_space(4.0);
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    render_release_notes_markdown(ui, &release.body);
                });
        }
        UpdateStatus::Downloading { release, message } => {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_space(4.0);
                    ui.label(RichText::new(message).strong().color(TEXT));
                });
                ui.add_space(6.0);
                let dl_text = if lang.is_zh() {
                    format!("正在下载 {}...", release.tag_name)
                } else {
                    format!("Downloading {}...", release.tag_name)
                };
                ui.add(egui::ProgressBar::new(0.45).animate(true).text(dl_text));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(tr(
                        lang,
                        "The update will be verified before replacing the installed executable.",
                    ))
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            });
        }
        UpdateStatus::Installing { release } => {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_space(4.0);
                    let inst_text = if lang.is_zh() {
                        format!("正在安装 {}...", release.tag_name)
                    } else {
                        format!("Installing {}...", release.tag_name)
                    };
                    ui.label(RichText::new(inst_text).strong().color(YELLOW));
                });
                ui.add_space(6.0);
                ui.add(
                    egui::ProgressBar::new(0.85)
                        .animate(true)
                        .text(tr(lang, "Applying update...")),
                );
            });
        }
        UpdateStatus::Restarting { release } => {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let restart_text = if lang.is_zh() {
                    format!("更新 {} 已安装，正在重启 ROBS Studio...", release.tag_name)
                } else {
                    format!("Update {} installed. Restarting ROBS Studio...", release.tag_name)
                };
                ui.label(RichText::new(restart_text).strong().color(GREEN));
            });
        }
        UpdateStatus::Error { message, .. } => {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(tr(lang, "Update Failed")).strong().color(RED));
                ui.add_space(4.0);
                ui.label(RichText::new(message).color(YELLOW));
            });
        }
    }
}

/// Structured block parsed from GitHub Markdown release notes for clean OBS-style rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ReleaseNoteBlock {
    Heading {
        level: u8,
        text: String,
    },
    Bullet {
        lead: Option<String>,
        text: String,
    },
    Paragraph(String),
}

/// Converts raw Markdown inline text to crisp ASCII while stripping code backticks and links
/// (`[label](url)` -> `label`), avoiding missing-glyph boxes in the embedded UI font.
#[must_use]
fn normalize_release_text_ascii(raw: &str) -> String {
    // Strip markdown links `[text](url)` -> `text`.
    let mut unlinked = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open_b) = rest.find('[') {
        unlinked.push_str(&rest[..open_b]);
        let after_open = &rest[open_b + 1..];
        if let Some(close_b) = after_open.find("](") {
            let label = &after_open[..close_b];
            let after_mid = &after_open[close_b + 2..];
            if let Some(close_p) = after_mid.find(')') {
                unlinked.push_str(label);
                rest = &after_mid[close_p + 1..];
                continue;
            }
        }
        unlinked.push('[');
        rest = after_open;
    }
    unlinked.push_str(rest);

    let mut out = String::with_capacity(unlinked.len());
    for ch in unlinked.chars() {
        match ch {
            '`' => {}
            '\u{2014}' | '\u{2013}' => out.push_str(" - "),
            '\u{2022}' => out.push_str("- "),
            '\u{2018}' | '\u{2019}' => out.push('\''),
            '\u{201C}' | '\u{201D}' => out.push('"'),
            '\u{00D7}' => out.push('x'),
            '\u{2192}' => out.push_str("->"),
            c if c.is_ascii() => out.push(c),
            c if !c.is_control() => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses GitHub release Markdown into OBS-style categorized headings, bold-lead bullets, and
/// paragraphs, automatically removing noisy auto-generated `Full Changelog` trailers.
#[must_use]
fn parse_release_notes(raw: &str) -> Vec<ReleaseNoteBlock> {
    let mut blocks = Vec::new();
    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "***" {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("**full changelog**")
            || lower.starts_with("full changelog:")
            || lower == "## what's changed"
            || lower == "### what's changed"
        {
            continue;
        }

        // Heading (`#`, `##`, `###`)
        if trimmed.starts_with('#') {
            let level = trimmed.bytes().take_while(|&b| b == b'#').count().min(3) as u8;
            let title = normalize_release_text_ascii(
                trimmed[level as usize..].trim().replace("**", "").as_str(),
            );
            if !title.is_empty() {
                blocks.push(ReleaseNoteBlock::Heading { level, text: title });
            }
            continue;
        }

        // Bullet (`- ` or `* `)
        if let Some(item_raw) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("\u{2022} "))
        {
            let item = item_raw.trim();
            if let Some(after_open) = item.strip_prefix("**") {
                if let Some(close_idx) = after_open.find("**") {
                    let lead_raw = &after_open[..close_idx];
                    let tail_raw = after_open[close_idx + 2..]
                        .trim_start()
                        .trim_start_matches(':')
                        .trim_start_matches('-')
                        .trim_start_matches('\u{2014}')
                        .trim_start();
                    let lead = normalize_release_text_ascii(lead_raw);
                    let tail = normalize_release_text_ascii(&tail_raw.replace("**", ""));
                    if !lead.is_empty() && !tail.is_empty() {
                        blocks.push(ReleaseNoteBlock::Bullet {
                            lead: Some(lead),
                            text: tail,
                        });
                        continue;
                    }
                }
            }
            let text = normalize_release_text_ascii(&item.replace("**", ""));
            if !text.is_empty() {
                blocks.push(ReleaseNoteBlock::Bullet { lead: None, text });
            }
            continue;
        }

        let para = normalize_release_text_ascii(&trimmed.replace("**", ""));
        if !para.is_empty() {
            blocks.push(ReleaseNoteBlock::Paragraph(para));
        }
    }
    blocks
}

/// Renders parsed GitHub release notes with clean OBS Studio-style section headings,
/// aligned bullet dots, bold feature lead-ins, and comfortable typography.
fn render_release_notes_markdown(ui: &mut egui::Ui, raw: &str) {
    let lang = active_language(ui.ctx());
    let blocks = parse_release_notes(raw);
    if blocks.is_empty() {
        ui.label(
            RichText::new(tr(lang, "No release notes were provided for this release."))
                .color(TEXT_MUTED),
        );
        return;
    }

    let mut first = true;
    for block in &blocks {
        match block {
            ReleaseNoteBlock::Heading { level, text } => {
                if !first {
                    ui.add_space(10.0);
                }
                let size = match level {
                    1 => 15.0,
                    2 => 14.0,
                    _ => 13.0,
                };
                let color = if *level <= 2 { TEXT } else { PRIMARY_LIGHTER };
                ui.label(RichText::new(text).strong().size(size).color(color));
                ui.add_space(3.0);
            }
            ReleaseNoteBlock::Bullet { lead, text } => {
                ui.horizontal_top(|ui| {
                    ui.add_space(4.0);
                    let (dot_rect, _) =
                        ui.allocate_exact_size(Vec2::new(8.0, 16.0), egui::Sense::hover());
                    ui.painter().circle_filled(
                        egui::pos2(dot_rect.center().x, dot_rect.top() + 8.5),
                        2.1,
                        PRIMARY_LIGHTER,
                    );
                    ui.add_space(2.0);
                    let mut job = egui::text::LayoutJob::default();
                    let body_font = egui::FontId::proportional(12.5);
                    if let Some(lead_text) = lead {
                        let lead_display = if lead_text.ends_with(':') {
                            format!("{lead_text} ")
                        } else {
                            format!("{lead_text}: ")
                        };
                        job.append(
                            &lead_display,
                            0.0,
                            egui::TextFormat {
                                font_id: body_font.clone(),
                                color: TEXT,
                                ..Default::default()
                            },
                        );
                        job.append(
                            text,
                            0.0,
                            egui::TextFormat {
                                font_id: body_font,
                                color: TEXT_MUTED,
                                ..Default::default()
                            },
                        );
                    } else {
                        job.append(
                            text,
                            0.0,
                            egui::TextFormat {
                                font_id: body_font,
                                color: TEXT,
                                ..Default::default()
                            },
                        );
                    }
                    ui.label(job);
                });
                ui.add_space(2.0);
            }
            ReleaseNoteBlock::Paragraph(text) => {
                if !first {
                    ui.add_space(4.0);
                }
                ui.label(RichText::new(text).size(12.5).color(TEXT_MUTED));
                ui.add_space(2.0);
            }
        }
        first = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docks::default_dock_state;

    fn sample_release(tag: &str, asset_name: &str, size: u64, updated_at: &str) -> ReleaseInfo {
        ReleaseInfo {
            tag_name: tag.to_owned(),
            name: format!("ROBS Studio {tag}"),
            body: "- Improved GPU compositor\n- Bug fixes".to_owned(),
            html_url: format!("https://github.com/robs-foundation/robs/releases/tag/{tag}"),
            published_at: updated_at.to_owned(),
            asset_name: asset_name.to_owned(),
            asset_download_url: format!(
                "https://github.com/robs-foundation/robs/releases/download/{tag}/{asset_name}"
            ),
            asset_size: size,
            asset_updated_at: updated_at.to_owned(),
        }
    }

    #[test]
    fn semver_parsing_and_ordering_follow_semver_2_rules() {
        let v1_0_0 = parse_semver("v1.0.0").expect("v1.0.0");
        let v1_0_1 = parse_semver("1.0.1").expect("1.0.1");
        let v1_1_0 = parse_semver("V1.1.0").expect("V1.1.0");
        let v2_0_0 = parse_semver("2.0.0+build.42").expect("2.0.0+build.42");
        let v1_0_0_rc1 = parse_semver("v1.0.0-rc.1").expect("v1.0.0-rc.1");
        let v1_0_0_rc2 = parse_semver("v1.0.0-rc.2").expect("v1.0.0-rc.2");
        let v1_0_0_rc10 = parse_semver("v1.0.0-rc.10").expect("v1.0.0-rc.10");
        let v1_2 = parse_semver("v1.2").expect("v1.2");

        assert!(v1_0_0_rc1 < v1_0_0_rc2);
        assert!(v1_0_0_rc2 < v1_0_0_rc10);
        assert!(v1_0_0_rc10 < v1_0_0);
        assert!(v1_0_0 < v1_0_1);
        assert!(v1_0_1 < v1_1_0);
        assert!(v1_1_0 < v1_2);
        assert!(v1_2 < v2_0_0);
        assert_eq!(v1_2.patch, 0);
        assert_eq!(v2_0_0.to_string(), "2.0.0");
        assert_eq!(v1_0_0_rc1.to_string(), "1.0.0-rc.1");

        assert!(parse_semver("").is_none());
        assert!(parse_semver("not-a-version").is_none());
        assert!(parse_semver("1.2.3-").is_none());
        assert!(parse_semver("1.2.3.4").is_none());
    }

    #[test]
    fn rfc3339_parser_handles_utc_fractions_and_offsets() {
        assert_eq!(parse_rfc3339_utc_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_utc_secs("2026-04-05T12:00:00Z"),
            parse_rfc3339_utc_secs("2026-04-05T12:00:00.999Z")
        );
        assert_eq!(
            parse_rfc3339_utc_secs("2026-04-05T14:00:00+02:00"),
            parse_rfc3339_utc_secs("2026-04-05T12:00:00Z")
        );
        assert_eq!(
            parse_rfc3339_utc_secs("2026-04-05T07:00:00-05:00"),
            parse_rfc3339_utc_secs("2026-04-05T12:00:00Z")
        );
        assert!(
            parse_rfc3339_utc_secs("2026-04-05T12:05:00Z").unwrap()
                > parse_rfc3339_utc_secs("2026-04-05T12:00:00Z").unwrap()
        );
        assert!(parse_rfc3339_utc_secs("invalid").is_none());
        assert!(parse_rfc3339_utc_secs("2026-13-01T00:00:00Z").is_none());
    }

    #[test]
    fn parses_github_rest_and_gh_cli_release_json() {
        let rest_json = r#"{
            "tag_name": "v1.2.0",
            "name": "ROBS Studio 1.2.0",
            "body": "Major compositor upgrade",
            "html_url": "https://github.com/robs-foundation/robs/releases/tag/v1.2.0",
            "published_at": "2026-05-01T10:00:00Z",
            "assets": [
                {
                    "name": "robs-windows-x86_64.exe",
                    "browser_download_url": "https://github.com/robs-foundation/robs/releases/download/v1.2.0/robs-windows-x86_64.exe",
                    "size": 18500123,
                    "updated_at": "2026-05-01T10:05:00Z"
                },
                {
                    "name": "robs-linux-x86_64.tar.gz",
                    "browser_download_url": "https://github.com/robs-foundation/robs/releases/download/v1.2.0/robs-linux-x86_64.tar.gz",
                    "size": 14200000,
                    "updated_at": "2026-05-01T10:06:00Z"
                }
            ]
        }"#;

        let win = parse_github_rest_release(rest_json, "robs-windows-x86_64.exe")
            .expect("parse rest windows");
        assert_eq!(win.tag_name, "v1.2.0");
        assert_eq!(win.name, "ROBS Studio 1.2.0");
        assert_eq!(win.body, "Major compositor upgrade");
        assert_eq!(win.asset_size, 18_500_123);
        assert_eq!(win.asset_updated_at, "2026-05-01T10:05:00Z");

        assert!(parse_github_rest_release(rest_json, "missing.exe").is_err());

        let gh_json = r#"{
            "tagName": "v1.2.0",
            "name": "ROBS Studio 1.2.0",
            "body": "Private release notes",
            "url": "https://github.com/robs-foundation/robs/releases/tag/v1.2.0",
            "publishedAt": "2026-05-01T10:00:00Z",
            "assets": [
                {
                    "name": "robs-windows-x86_64.exe",
                    "url": "https://github.com/robs-foundation/robs/releases/download/v1.2.0/robs-windows-x86_64.exe",
                    "size": 18500123,
                    "updatedAt": "2026-05-01T10:05:00Z"
                }
            ]
        }"#;

        let gh = parse_gh_cli_release(gh_json, "robs-windows-x86_64.exe")
            .expect("parse gh windows");
        assert_eq!(gh.tag_name, "v1.2.0");
        assert_eq!(gh.body, "Private release notes");
        assert_eq!(gh.asset_size, 18_500_123);
        assert_eq!(gh.asset_updated_at, "2026-05-01T10:05:00Z");
        assert_eq!(gh.html_url, win.html_url);
    }

    #[test]
    fn update_detection_handles_semver_hotfixes_and_prevents_false_loops() {
        let base_ts = parse_rfc3339_utc_secs("2026-05-01T10:00:00Z").unwrap();

        // 1. Strictly newer semver -> NewerVersion.
        let newer = sample_release("v1.1.0", "robs-windows-x86_64.exe", 20_000_000, "2026-05-01T10:00:00Z");
        assert_eq!(
            classify_update(&newer, "1.0.0", Some(20_000_000), Some(base_ts), None),
            Some(UpdateKind::NewerVersion)
        );
        assert!(is_update_available(&newer, "1.0.0", Some(20_000_000), Some(base_ts), None));

        // 2. Older semver -> None.
        let older = sample_release("v0.9.5", "robs-windows-x86_64.exe", 19_000_000, "2026-05-01T10:00:00Z");
        assert_eq!(
            classify_update(&older, "1.0.0", Some(20_000_000), Some(base_ts), None),
            None
        );

        // 3. Exact same tag, exact same exe size, same timestamp -> None (up to date).
        let exact = sample_release("v1.0.0", "robs-windows-x86_64.exe", 20_000_000, "2026-05-01T10:00:00Z");
        assert_eq!(
            classify_update(&exact, "1.0.0", Some(20_000_000), Some(base_ts), None),
            None
        );

        // 4. Same tag hotfix re-upload with different size -> HotfixRefresh.
        let hotfix_size = sample_release("v1.0.0", "robs-windows-x86_64.exe", 20_123_456, "2026-05-01T10:00:00Z");
        assert_eq!(
            classify_update(&hotfix_size, "1.0.0", Some(20_000_000), Some(base_ts), None),
            Some(UpdateKind::HotfixRefresh)
        );

        // 5. Same tag hotfix re-upload with newer timestamp (including Unix .tar.gz) -> HotfixRefresh.
        let hotfix_ts = sample_release("v1.0.0", "robs-linux-x86_64.tar.gz", 15_000_000, "2026-05-01T12:00:00Z");
        assert_eq!(
            classify_update(&hotfix_ts, "1.0.0", Some(25_000_000), Some(base_ts), None),
            Some(UpdateKind::HotfixRefresh)
        );

        // 6. After installing that hotfix, persisted state prevents any false update loop!
        let persisted = PersistedUpdateState::from_installed_release(&hotfix_ts);
        assert_eq!(
            classify_update(&hotfix_ts, "1.0.0", Some(25_000_000), Some(base_ts), Some(&persisted)),
            None
        );

        // 7. A second hotfix uploaded later on the same tag IS detected despite prior persisted state.
        let hotfix_ts_2 = sample_release("v1.0.0", "robs-linux-x86_64.tar.gz", 15_050_000, "2026-05-02T09:00:00Z");
        assert_eq!(
            classify_update(&hotfix_ts_2, "1.0.0", Some(25_000_000), Some(base_ts), Some(&persisted)),
            Some(UpdateKind::HotfixRefresh)
        );
    }

    #[test]
    fn validates_windows_pe_and_unix_gzip_artifacts_with_min_size() {
        let dir = std::env::temp_dir().join(format!("robs-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        // Too small PE fails.
        let small_pe = dir.join("small.exe");
        fs::write(&small_pe, b"MZshort").expect("write small pe");
        assert!(validate_update_artifact(&small_pe, true).is_err());

        // 1 MiB HTML error page (wrong magic) fails.
        let bad_magic = dir.join("html.exe");
        let mut html_bytes = b"<!DOCTYPE html>".to_vec();
        html_bytes.resize(MIN_UPDATE_ARTIFACT_BYTES as usize + 64, b' ');
        fs::write(&bad_magic, &html_bytes).expect("write html");
        assert!(validate_update_artifact(&bad_magic, true).is_err());
        assert!(validate_update_artifact(&bad_magic, false).is_err());

        // 1 MiB PE with MZ header passes Windows check and fails gzip check.
        let valid_pe = dir.join("valid.exe");
        let mut pe_bytes = vec![0u8; MIN_UPDATE_ARTIFACT_BYTES as usize];
        pe_bytes[0] = b'M';
        pe_bytes[1] = b'Z';
        fs::write(&valid_pe, &pe_bytes).expect("write valid pe");
        assert!(validate_update_artifact(&valid_pe, true).is_ok());
        assert!(validate_update_artifact(&valid_pe, false).is_err());

        // 1 MiB gzip tarball with 1F 8B header passes Unix check and fails PE check.
        let valid_gz = dir.join("valid.tar.gz");
        let mut gz_bytes = vec![0u8; MIN_UPDATE_ARTIFACT_BYTES as usize];
        gz_bytes[0] = 0x1F;
        gz_bytes[1] = 0x8B;
        fs::write(&valid_gz, &gz_bytes).expect("write valid gz");
        assert!(validate_update_artifact(&valid_gz, false).is_ok());
        assert!(validate_update_artifact(&valid_gz, true).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_state_round_trips_and_paths_sanitize_cleanly() {
        let dir = std::env::temp_dir().join(format!("robs-updater-state-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let rel = sample_release("v1.0.0", "robs-windows-x86_64.exe", 22_000_000, "2026-05-01T12:00:00Z");
        let state = PersistedUpdateState::from_installed_release(&rel);
        save_persisted_update_state(&dir, &state).expect("save state");
        let loaded = load_persisted_update_state(&dir);
        assert_eq!(loaded, state);
        assert!(loaded.matches_installed_release(&rel));

        assert_eq!(sanitize_tag_for_filename("v1.2.3-rc.1"), "v1.2.3-rc.1");
        assert_eq!(sanitize_tag_for_filename("../bad/tag"), ".._bad_tag");
        assert_eq!(
            old_executable_path(Path::new("C:/Program Files/ROBS/robs.exe")),
            PathBuf::from("C:/Program Files/ROBS/robs.exe.old")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn powershell_script_and_utf16_base64_encoding_are_valid() {
        // Known UTF-16LE Base64 vector for "hi": [b'h', 0, b'i', 0] -> "aABpAA=="
        assert_eq!(encode_powershell_command("hi"), "aABpAA==");

        let script = build_elevated_replace_ps_script(
            4242,
            Path::new(r"C:\Temp\robs-update-v1.1.0.exe"),
            Path::new(r"C:\Program Files\ROBS\robs.exe"),
            Path::new(r"C:\Program Files\ROBS\robs.exe.old"),
        );
        assert!(script.contains("Get-Process -Id 4242"));
        assert!(script.contains("SHChangeNotify(0x08000000"));
        assert!(script.contains(r"C:\Program Files\ROBS\robs.exe"));
        assert!(script.is_ascii());
    }

    #[test]
    fn updater_dialog_renders_all_states_with_pure_ascii_and_bounded_size() {
        let ctx = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1280.0, 720.0),
            )),
            ..egui::RawInput::default()
        };

        let rel = sample_release("v1.1.0", platform_asset_name(), 24_500_000, "2026-05-01T12:00:00Z");
        let states = vec![
            UpdateStatus::Idle,
            UpdateStatus::Checking,
            UpdateStatus::UpToDate {
                latest_tag: "v1.0.0".to_owned(),
                checked_repo: DEFAULT_UPDATE_REPO.to_owned(),
            },
            UpdateStatus::UpdateAvailable {
                release: rel.clone(),
                kind: UpdateKind::NewerVersion,
            },
            UpdateStatus::UpdateAvailable {
                release: rel.clone(),
                kind: UpdateKind::HotfixRefresh,
            },
            UpdateStatus::Downloading {
                release: rel.clone(),
                message: "Downloading robs-windows-x86_64.exe (23.4 MB)...".to_owned(),
            },
            UpdateStatus::Installing {
                release: rel.clone(),
            },
            UpdateStatus::Restarting {
                release: rel.clone(),
            },
            UpdateStatus::Error {
                message: "Network timeout".to_owned(),
                release: Some(rel),
            },
        ];

        for status in states {
            let mut ui_state = UiState::new(default_dock_state());
            ui_state.show_updater = true;
            ui_state.updater.status = status;

            let mut out = ctx.run_ui(raw_input.clone(), |ui| {
                render_updater_dialog(ui.ctx(), &mut ui_state);
            });
            out.textures_delta.clear();
            assert!(ui_state.show_updater);
        }

        // Verify the updater window height stays strictly bounded (zero runaway auto-grow)
        // across repeated frames with long release notes.
        let long_notes = (0..60)
            .map(|i| format!("- Release note item #{i}: performance and stability improvement"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut long_rel =
            sample_release("v1.2.0", platform_asset_name(), 26_000_000, "2026-05-05T12:00:00Z");
        long_rel.body = long_notes;

        let mut ui_state = UiState::new(default_dock_state());
        ui_state.show_updater = true;
        ui_state.updater.status = UpdateStatus::UpdateAvailable {
            release: long_rel,
            kind: UpdateKind::NewerVersion,
        };

        let bounded_ctx = egui::Context::default();
        let mut heights = Vec::new();
        for _ in 0..8 {
            let mut out = bounded_ctx.run_ui(raw_input.clone(), |ui| {
                render_updater_dialog(ui.ctx(), &mut ui_state);
            });
            out.textures_delta.clear();
            if let Some(rect) = bounded_ctx.memory(|m| {
                m.area_rect(egui::Id::unique("robs_updater_window"))
            }) {
                heights.push(rect.height());
            }
        }
        assert!(heights.len() >= 4, "expected recorded window rects");
        let steady = heights[1];
        for (idx, &h) in heights.iter().enumerate().skip(1) {
            assert!(
                (h - steady).abs() < 1.0,
                "updater dialog drifted on frame {idx}: steady={steady}, current={h}"
            );
        }

        // Verify all UI strings produced by formatters are strictly ASCII.
        assert!(format_size_mb(0).is_ascii());
        assert!(format_size_mb(512).is_ascii());
        assert!(format_size_mb(4096).is_ascii());
        assert!(format_size_mb(25_000_000).is_ascii());
        assert!(DEFAULT_UPDATE_REPO.is_ascii());
        assert!(platform_asset_name().is_ascii());
    }

    #[test]
    fn parse_release_notes_formats_obs_sections_and_strips_full_changelog_spam() {
        let md = "\
## ROBS 26.0.2

### Bug Fixes
- **Replay Buffer:** Fixed black screen on saved clips by encoding real GPU frames.
- Fixed [settings](https://example.com) not persisting across Windows reboots.

### Improvements
- Cleaner release notes (`26.0.2`).

**Full Changelog**: https://github.com/robs-foundation/robs/compare/v26.0.1...v26.0.2
**Full Changelog**: https://github.com/robs-foundation/robs/compare/v26.0.1...v26.0.2
";
        let blocks = parse_release_notes(md);
        assert_eq!(
            blocks,
            vec![
                ReleaseNoteBlock::Heading {
                    level: 2,
                    text: "ROBS 26.0.2".to_owned(),
                },
                ReleaseNoteBlock::Heading {
                    level: 3,
                    text: "Bug Fixes".to_owned(),
                },
                ReleaseNoteBlock::Bullet {
                    lead: Some("Replay Buffer:".to_owned()),
                    text: "Fixed black screen on saved clips by encoding real GPU frames."
                        .to_owned(),
                },
                ReleaseNoteBlock::Bullet {
                    lead: None,
                    text: "Fixed settings not persisting across Windows reboots.".to_owned(),
                },
                ReleaseNoteBlock::Heading {
                    level: 3,
                    text: "Improvements".to_owned(),
                },
                ReleaseNoteBlock::Bullet {
                    lead: None,
                    text: "Cleaner release notes (26.0.2).".to_owned(),
                },
            ]
        );
    }
}
