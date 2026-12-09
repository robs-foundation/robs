//! Simplified Chinese (`zh-CN`) and English (`en-US`) localization for `robs-setup`.
//!
//! Keeps all non-ASCII localized strings isolated from [`crate::wizard`] so `wizard.rs`
//! remains 100% pure ASCII while rendering native Simplified Chinese UI labels via the
//! OS CJK fallback font registered in [`crate::wizard::apply_setup_theme`].

use std::path::Path;

pub use robs_core::{UiLanguage, detect_system_language};

use crate::installer::HardwareRecommendation;

/// Returns the English language button label shown in the sidebar language switcher.
#[must_use]
pub const fn lang_en_label() -> &'static str {
    "English"
}

/// Returns the Simplified Chinese language button label shown in the sidebar language switcher.
#[must_use]
pub const fn lang_zh_label() -> &'static str {
    "简体中文"
}

/// Returns the localized setup window title.
#[must_use]
pub const fn window_title(lang: UiLanguage) -> &'static str {
    lang.pick("ROBS Studio Setup", "ROBS Studio 安装程序")
}

/// Translates a static English `robs-setup` UI label into the active [`UiLanguage`].
#[must_use]
pub fn tr(lang: UiLanguage, en: &'static str) -> &'static str {
    if !lang.is_zh() {
        return en;
    }

    match en {
        // Sidebar & steps
        "Welcome" => "欢迎",
        "Install Location" => "安装位置",
        "OBS Migration" => "OBS 迁移",
        "Auto-Config" => "自动配置",
        "Finish" => "完成",
        "Pure Rust + wgpu" => "纯 Rust + wgpu",
        "Clean-Room Broadcast Suite" => "原生直播与录屏套件",

        // Step 1: Welcome
        "Welcome to ROBS Studio Setup" => "欢迎使用 ROBS Studio 安装向导",
        "This wizard will install ROBS Studio on your computer, tune broadcast defaults for your hardware, and optionally migrate your existing OBS Studio workspace." => {
            "本向导将在您的计算机上安装 ROBS Studio，根据您的硬件自动优化直播与录制默认参数，并可选择迁移现有的 OBS Studio 工作区。"
        }
        "Included in this Installation" => "本次安装包含",
        "Clean-Room Rust Core" => "纯 Rust 核心引擎",
        "Memory-safe scene graph, low-latency audio mixer, and atomic TOML/JSON storage." => {
            "内存安全的场景图、低延迟音频混音器，以及原子化的 TOML/JSON 配置存储。"
        }
        "wgpu Compositor & Native UI" => "wgpu 合成器与原生界面",
        "Hardware-accelerated GPU rendering paired with a crisp Yami dark studio workspace." => {
            "硬件加速 GPU 渲染，搭配清爽的 Yami 深色演播室工作区。"
        }
        "1-Click Legacy OBS Migration" => "一键迁移旧版 OBS 配置",
        "Non-destructively imports profiles, stream keys, and scene collections from OBS." => {
            "以只读无损方式从 OBS 导入配置文件、推流密钥与场景集合。"
        }
        "Legacy OBS Studio Installation Detected" => "检测到已安装的旧版 OBS Studio",
        "You can review and enable 1:1 non-destructive migration in Step 3." => {
            "您可以在第 3 步中查看并启用 1:1 无损迁移。"
        }
        "Fresh ROBS Studio Installation" => "全新安装 ROBS Studio",
        "No legacy OBS Studio configuration was auto-detected. ROBS will create a tuned workspace, or you can pick a custom OBS folder in Step 3." => {
            "未自动检测到旧版 OBS Studio 配置。ROBS 将为您创建优化后的默认工作区，您也可以在第 3 步手动指定 OBS 配置目录。"
        }

        // Step 2: Install Location & Shortcuts
        "Install Location & Shortcuts" => "安装位置与快捷方式",
        "Choose where ROBS Studio and its system shortcuts should be installed." => {
            "选择 ROBS Studio 的安装目录及需要创建的系统快捷方式。"
        }
        "Destination Folder" => "目标安装目录",
        "Browse..." => "浏览...",
        "Select ROBS Installation Directory" => "选择 ROBS 安装目录",
        "Auto-download disabled and no local robs binary found (only configuration and shortcuts will be set up)." => {
            "已禁用自动下载且未找到本地 robs 可执行文件（本次仅配置目录与快捷方式）。"
        }
        "Desktop Integration" => "桌面与系统集成",
        "Create Start Menu / Applications launcher shortcut" => {
            "创建开始菜单 / 应用程序启动器快捷方式"
        }
        "Create Desktop shortcut for ROBS Studio" => "为 ROBS Studio 创建桌面快捷方式",
        "Install uninstaller and register in Windows Installed Apps" => {
            "安装卸载程序并在 Windows 已安装应用中注册"
        }

        // Step 3: Legacy OBS Migration
        "Legacy OBS Studio Migration" => "旧版 OBS Studio 迁移",
        "Import your existing OBS Studio settings, profiles, and scene collections 1:1. Your original OBS Studio folder is strictly read-only and is never modified." => {
            "1:1 导入您现有的 OBS Studio 设置、配置文件和场景集合。原始 OBS Studio 目录仅以只读方式访问，绝不会被修改。"
        }
        "Enable 1:1 non-destructive migration from legacy OBS Studio" => {
            "启用旧版 OBS Studio 1:1 无损迁移"
        }
        "Overwrite previously migrated ROBS configs (re-import fresh from OBS)" => {
            "覆盖之前已迁移的 ROBS 配置（从 OBS 重新完整导入）"
        }
        "OBS Studio Configuration Folder" => "OBS Studio 配置目录",
        "Select Legacy OBS Studio Config Folder" => "选择旧版 OBS Studio 配置目录",
        "Re-scan" => "重新扫描",
        "Profiles" => "配置文件",
        "(none)" => "（无）",
        "Scene Collections" => "场景集合",
        "No OBS Studio directory selected. Use Browse... to locate an existing obs-studio config folder, or proceed without migration." => {
            "未选择 OBS Studio 目录。请点击“浏览...”定位现有的 obs-studio 配置文件夹，或直接跳过迁移继续安装。"
        }

        // Step 4: Hardware Auto-Configuration
        "Hardware Auto-Configuration" => "硬件自动配置",
        "ROBS inspected your CPU and memory to recommend balanced broadcast and crash-resilient Hybrid MP4 recording defaults." => {
            "ROBS 已检测您的 CPU 和内存规格，为您推荐兼顾画质与性能的推流及防损坏 Hybrid MP4 录制默认参数。"
        }
        "Detected CPU" => "检测到的 CPU",
        "Detected RAM" => "检测到的内存",
        "Base Canvas" => "基础画布分辨率",
        "Scaled Output" => "缩放输出分辨率",
        "Bitrate (Video / Audio)" => "码率（视频 / 音频）",
        "Recording Format" => "录制格式",
        "Note: If legacy OBS migration creates global.toml, your migrated active profile is preserved." => {
            "注意：如果旧版 OBS 迁移生成了 global.toml，系统将保留您迁移过来的当前配置文件。"
        }

        // Step 5: Installing & Complete
        "Preparing installation..." => "正在准备安装...",
        "Installing ROBS Studio" => "正在安装 ROBS Studio",
        "Please wait while Setup installs ROBS Studio on your computer." => {
            "安装程序正在您的计算机上安装 ROBS Studio，请稍候。"
        }
        "Dry-Run Preview Complete" => "模拟安装预览完成",
        "ROBS Studio Installation Complete" => "ROBS Studio 安装完成",
        "Launch ROBS Studio when setup closes" => "关闭安装向导后立即启动 ROBS Studio",
        "Disabled in dry-run preview mode." => "模拟预览模式下已禁用启动。",
        "ROBS Studio binary was not installed (check Installation details below)." => {
            "未安装 ROBS Studio 主程序（请展开下方“安装详情”查看）。"
        }
        "Legacy OBS Migration Summary" => "旧版 OBS 迁移摘要",
        "Installation details" => "安装详情",
        "Installation Failed" => "安装失败",

        // Footer controls
        "Cancel" => "取消",
        "Installing in background..." => "正在后台安装...",
        "Dry-run preview mode - no disk changes made" => "模拟预览模式 — 不会修改磁盘文件",
        "Next >" => "下一步 >",
        "< Back" => "< 上一步",
        "Preview Install" => "预览安装",
        "Install" => "安装",
        "Installing..." => "正在安装...",
        "Close" => "关闭",
        "Retry Install" => "重试安装",

        other => other,
    }
}

/// Formats the sidebar setup version subtitle.
#[must_use]
pub fn setup_version_label(lang: UiLanguage, version: &str) -> String {
    if lang.is_zh() {
        format!("安装程序 v{version}")
    } else {
        format!("Setup v{version}")
    }
}

/// Formats the detected OBS Studio summary banner line on Step 1.
#[must_use]
pub fn obs_detected_counts(
    lang: UiLanguage,
    profiles: usize,
    collections: usize,
    path: &Path,
) -> String {
    if lang.is_zh() {
        format!(
            "在 {} 找到 {profiles} 个配置文件和 {collections} 个场景集合",
            path.display()
        )
    } else {
        format!(
            "Found {profiles} profile(s) and {collections} scene collection(s) at {}",
            path.display()
        )
    }
}

/// Formats the user configuration directory label on Step 2.
#[must_use]
pub fn user_config_folder(lang: UiLanguage, path: &Path) -> String {
    if lang.is_zh() {
        format!("用户配置目录：{}", path.display())
    } else {
        format!("User Configuration Folder: {}", path.display())
    }
}

/// Formats the ready local binary path label on Step 2.
#[must_use]
pub fn local_binary_ready(lang: UiLanguage, path: &Path) -> String {
    if lang.is_zh() {
        format!("已就绪本地程序：{}", path.display())
    } else {
        format!("Local binary ready: {}", path.display())
    }
}

/// Formats the GitHub Releases auto-download checkbox label on Step 2.
#[must_use]
pub fn auto_download_checkbox(lang: UiLanguage, repo: &str) -> String {
    if lang.is_zh() {
        format!("从 GitHub Releases 自动下载最新版 ROBS Studio ({repo})")
    } else {
        format!("Download latest ROBS Studio from GitHub Releases ({repo})")
    }
}

/// Formats the GitHub Releases auto-download helper note on Step 2.
#[must_use]
pub fn auto_download_note(lang: UiLanguage, repo: &str) -> String {
    if lang.is_zh() {
        format!("将从 github.com/{repo}/releases 获取最新发行版本")
    } else {
        format!("Will fetch the latest signed release from github.com/{repo}/releases")
    }
}

/// Formats the discovered OBS profile/collection count heading on Step 3.
#[must_use]
pub fn obs_discovered_header(lang: UiLanguage, profiles: usize, collections: usize) -> String {
    if lang.is_zh() {
        format!("已发现：{profiles} 个配置文件 | {collections} 个场景集合")
    } else {
        format!("Discovered: {profiles} Profile(s) | {collections} Scene Collection(s)")
    }
}

/// Formats the hardware auto-config profile checkbox label on Step 4.
#[must_use]
pub fn autoconfig_profile_checkbox(lang: UiLanguage, profile_name: &str) -> String {
    if lang.is_zh() {
        format!("生成硬件优化配置文件 (profiles/{profile_name}.toml)")
    } else {
        format!("Generate tuned hardware profile (profiles/{profile_name}.toml)")
    }
}

/// Formats the detected logical CPU core count on Step 4.
#[must_use]
pub fn cpu_cores_value(lang: UiLanguage, cores: usize) -> String {
    if lang.is_zh() {
        format!("{cores} 个逻辑核心")
    } else {
        format!("{cores} logical core(s)")
    }
}

/// Formats a localized summary for a [`HardwareRecommendation`] on Step 4.
#[must_use]
pub fn hardware_summary(lang: UiLanguage, rec: &HardwareRecommendation) -> String {
    if !lang.is_zh() {
        return rec.summary.clone();
    }

    let cores = rec.cpu_cores;
    let ram = rec.total_memory_gb;
    if cores >= 8 && ram >= 16 {
        format!(
            "高性能设备（{cores} 核，{ram} GB 内存）：推荐 1080p60、{} kbps（Hybrid MP4）。",
            rec.video_bitrate_kbps
        )
    } else if cores >= 4 && ram >= 8 {
        format!(
            "均衡中端设备（{cores} 核，{ram} GB 内存）：推荐 1080p 画布缩放至 720p60 输出、{} kbps（Hybrid MP4）。",
            rec.video_bitrate_kbps
        )
    } else if cores >= 4 {
        format!(
            "标准四核设备（{cores} 核，{ram} GB 内存）：推荐 1080p30、{} kbps（Hybrid MP4）。",
            rec.video_bitrate_kbps
        )
    } else {
        format!(
            "轻量 / 低功耗设备（{cores} 核，{ram} GB 内存）：推荐 720p30、{} kbps（Hybrid MP4）。",
            rec.video_bitrate_kbps
        )
    }
}

/// Formats the installed destination path subtitle on Step 5.
#[must_use]
pub fn installed_to(lang: UiLanguage, path: &Path) -> String {
    if lang.is_zh() {
        format!("已安装到 {}", path.display())
    } else {
        format!("Installed to {}", path.display())
    }
}

/// Formats the non-fatal warning count notice on Step 5.
#[must_use]
pub fn completed_with_warnings(lang: UiLanguage, count: usize) -> String {
    if lang.is_zh() {
        format!("安装已完成，包含 {count} 条非致命提示。可展开“安装详情”查看。")
    } else {
        format!(
            "Completed with {count} non-fatal notice(s). Expand Installation details to review."
        )
    }
}

/// Formats the OBS migration overview line on Step 5.
#[must_use]
pub fn migration_summary_line(
    lang: UiLanguage,
    global_migrated: bool,
    profiles: usize,
    collections: usize,
) -> String {
    if lang.is_zh() {
        let global_state = if global_migrated { "已迁移" } else { "已保留" };
        format!("全局配置：{global_state} | 配置文件：{profiles} | 场景集合：{collections}")
    } else {
        let global_state = if global_migrated {
            "Migrated"
        } else {
            "Preserved"
        };
        format!(
            "Global config: {global_state} | Profiles: {profiles} | Scene Collections: {collections}"
        )
    }
}

/// Formats an individual migrated scene collection statistics line on Step 5.
#[must_use]
pub fn collection_stats_line(
    lang: UiLanguage,
    name: &str,
    scenes: usize,
    sources: usize,
    filters: usize,
    transitions: usize,
) -> String {
    if lang.is_zh() {
        format!(
            "  - {name}：{scenes} 个场景、{sources} 个来源、{filters} 个滤镜、{transitions} 个转场"
        )
    } else {
        format!(
            "  - {name}: {scenes} scene(s), {sources} source(s), {filters} filter(s), {transitions} transition(s)"
        )
    }
}

/// Formats the destination folder line shown below the progress bar during installation.
#[must_use]
pub fn destination_line(lang: UiLanguage, path: &Path) -> String {
    if lang.is_zh() {
        format!("目标路径：{}", path.display())
    } else {
        format!("Destination: {}", path.display())
    }
}

/// Translates background installation progress status messages from [`crate::installer`].
#[must_use]
pub fn tr_progress_status(lang: UiLanguage, status: &str) -> String {
    if !lang.is_zh() {
        return status.to_owned();
    }

    let translated = match status {
        "Downloading ROBS Studio from GitHub & installing..." => {
            "正在从 GitHub 下载并安装 ROBS Studio..."
        }
        "Preparing ROBS Studio installation..." => "正在准备安装 ROBS Studio...",
        "Preparing installation directories..." => "正在准备安装目录...",
        "Installing ROBS Studio application files..." => "正在安装 ROBS Studio 程序文件...",
        "Checking ROBS Studio binary..." => "正在检查 ROBS Studio 可执行文件...",
        "Configuring ROBS Studio workspace..." => "正在配置 ROBS Studio 工作区...",
        "Creating shortcuts and registering uninstaller..." => {
            "正在创建快捷方式并注册卸载程序..."
        }
        "Migrating legacy OBS Studio profiles and scenes..." => {
            "正在迁移旧版 OBS Studio 配置文件和场景..."
        }
        "Applying hardware auto-configuration profile..." => "正在应用硬件自动配置文件...",
        "Installation complete." => "安装完成。",
        other => other,
    };
    translated.to_owned()
}

/// Returns the localized error shown if the background install worker disconnects unexpectedly.
#[must_use]
pub fn worker_disconnected_error(lang: UiLanguage) -> String {
    lang.pick(
        "Background installation worker terminated unexpectedly.",
        "后台安装线程意外中止。",
    )
    .to_owned()
}

/// Returns the localized error shown when launching ROBS fails because the binary is missing.
#[must_use]
pub fn launch_error_missing_binary(lang: UiLanguage) -> String {
    lang.pick(
        "ROBS Studio executable was not found on disk. Place robs.exe next to \
         robs-setup.exe or enable GitHub auto-download.",
        "在磁盘上未找到 ROBS Studio 可执行文件。请将 robs.exe 放在 robs-setup.exe 同目录下，或启用 GitHub 自动下载。",
    )
    .to_owned()
}

/// Returns the localized error shown when spawning the installed ROBS executable fails.
#[must_use]
pub fn launch_error_failed(lang: UiLanguage, path: &Path, err: &dyn std::fmt::Display) -> String {
    if lang.is_zh() {
        format!("无法启动“{}”：{err}", path.display())
    } else {
        format!("Failed to launch '{}': {err}", path.display())
    }
}

/// Returns the localized Windows uninstall confirmation dialog title.
#[must_use]
pub const fn uninstall_confirm_title(lang: UiLanguage) -> &'static str {
    lang.pick("Uninstall ROBS Studio", "卸载 ROBS Studio")
}

/// Returns the localized Windows uninstall confirmation dialog message.
#[must_use]
pub fn uninstall_confirm_body(lang: UiLanguage, install_dir: &Path) -> String {
    if lang.is_zh() {
        format!(
            "确定要从以下位置卸载 ROBS Studio 吗？\n{}\n\n\
             您在 %APPDATA%\\robs 中的配置文件、设置和场景集合将被保留。",
            install_dir.display()
        )
    } else {
        format!(
            "Are you sure you want to uninstall ROBS Studio from:\n{}\n\n\
             Your profiles, settings, and scene collections in %APPDATA%\\robs will be preserved.",
            install_dir.display()
        )
    }
}

/// Returns the localized Windows uninstall success dialog title.
#[must_use]
pub const fn uninstall_done_title(lang: UiLanguage) -> &'static str {
    lang.pick("ROBS Studio Uninstalled", "ROBS Studio 已卸载")
}

/// Returns the localized Windows uninstall success dialog message.
#[must_use]
pub const fn uninstall_done_body(lang: UiLanguage) -> &'static str {
    lang.pick(
        "ROBS Studio has been completely removed from your computer.\n\n\
         Your user configuration and scenes in %APPDATA%\\robs were preserved.",
        "ROBS Studio 已从您的计算机上彻底移除。\n\n\
         您在 %APPDATA%\\robs 中的用户配置和场景集合已保留。",
    )
}

/// Returns the localized Windows uninstall failure dialog title.
#[must_use]
pub const fn uninstall_failed_title(lang: UiLanguage) -> &'static str {
    lang.pick("ROBS Studio Uninstall Failed", "ROBS Studio 卸载失败")
}

/// Returns the localized Windows uninstall failure dialog message.
#[must_use]
pub fn uninstall_failed_body(lang: UiLanguage, err: &str) -> String {
    if lang.is_zh() {
        format!("无法完成 ROBS Studio 卸载：\n\n{err}")
    } else {
        format!("Could not finish uninstalling ROBS Studio:\n\n{err}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::recommend_for_specs;

    #[test]
    fn tr_translates_setup_wizard_strings_for_zh_cn() {
        assert_eq!(tr(UiLanguage::EnUs, "Welcome"), "Welcome");
        assert_eq!(tr(UiLanguage::ZhCn, "Welcome"), "欢迎");
        assert_eq!(tr(UiLanguage::ZhCn, "Install"), "安装");
        assert_eq!(tr(UiLanguage::ZhCn, "Finish"), "完成");
        assert_eq!(
            tr_progress_status(UiLanguage::ZhCn, "Installation complete."),
            "安装完成。"
        );
    }

    #[test]
    fn hardware_summary_and_uninstall_strings_localize_cleanly() {
        let rec = recommend_for_specs(12, 32);
        assert_eq!(hardware_summary(UiLanguage::EnUs, &rec), rec.summary);
        assert!(hardware_summary(UiLanguage::ZhCn, &rec).contains("高性能设备"));

        let body = uninstall_confirm_body(UiLanguage::ZhCn, Path::new(r"C:\Program Files\ROBS"));
        assert!(body.contains("卸载 ROBS Studio"));
        assert!(body.contains(r"C:\Program Files\ROBS"));
    }
}
