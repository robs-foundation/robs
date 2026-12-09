//! Internationalization (i18n) and Simplified Chinese (`zh-CN`) localization for `robs-app`.
//!
//! Stores the active [`UiLanguage`] and transient live-preview override on `egui::Context`
//! temporary memory (mirroring [`crate::theme`]) so switching languages in **Settings -> General**
//! updates every menu, dock, dialog, tooltip, and status bar label immediately and reverts cleanly
//! on Cancel.

use egui::Id;
pub use robs_core::UiLanguage;

/// Temp-memory key holding the currently active [`UiLanguage`] on an `egui::Context`.
const ACTIVE_LANGUAGE_KEY: &str = "robs_active_language";

/// Temp-memory key holding an optional live Settings preview [`UiLanguage`] override.
const PREVIEW_LANGUAGE_OVERRIDE_KEY: &str = "robs_preview_language_override";

/// Returns the currently active [`UiLanguage`] stored on `ctx`, defaulting to [`UiLanguage::EnUs`].
#[must_use]
pub fn active_language(ctx: &egui::Context) -> UiLanguage {
    ctx.data(|d| d.get_temp::<UiLanguage>(Id::unique(ACTIVE_LANGUAGE_KEY)))
        .unwrap_or(UiLanguage::EnUs)
}

/// Stores the active [`UiLanguage`] on `ctx` for all UI widgets rendered this frame.
pub fn set_active_language(ctx: &egui::Context, lang: UiLanguage) {
    ctx.data_mut(|d| {
        d.insert_temp(Id::unique(ACTIVE_LANGUAGE_KEY), lang);
    });
}

/// Stores or clears a transient live-preview [`UiLanguage`] override while the Settings dialog
/// is open so Language dropdown changes preview immediately and revert cleanly on Cancel.
pub fn set_preview_language_override(ctx: &egui::Context, override_lang: Option<UiLanguage>) {
    ctx.data_mut(|d| match override_lang {
        Some(lang) => {
            d.insert_temp(Id::unique(PREVIEW_LANGUAGE_OVERRIDE_KEY), lang);
        }
        None => {
            let _ = d.remove_temp::<UiLanguage>(Id::unique(PREVIEW_LANGUAGE_OVERRIDE_KEY));
        }
    });
}

/// Returns the active live-preview [`UiLanguage`] override set by the Settings dialog, if any.
#[must_use]
pub fn preview_language_override(ctx: &egui::Context) -> Option<UiLanguage> {
    ctx.data(|d| d.get_temp::<UiLanguage>(Id::unique(PREVIEW_LANGUAGE_OVERRIDE_KEY)))
}

/// Convenience helper that translates `en` using the active [`UiLanguage`] stored on `ctx`.
#[must_use]
pub fn t<'a>(ctx: &egui::Context, en: &'a str) -> &'a str {
    tr(active_language(ctx), en)
}

/// Translates a hotkey binding label (including dynamic scene/transition/source templates).
#[must_use]
pub fn tr_hotkey_label(lang: UiLanguage, en_label: &str) -> String {
    if !lang.is_zh() {
        return en_label.to_owned();
    }
    if let Some(name) = en_label.strip_prefix("Transition: ") {
        return format!("转场：{name}");
    }
    if let Some(name) = en_label.strip_prefix("Switch to scene: ") {
        return format!("切换至场景：{name}");
    }
    if let Some(name) = en_label.strip_suffix(": Mute") {
        return format!("{name}：静音");
    }
    if let Some(name) = en_label.strip_suffix(": Unmute") {
        return format!("{name}：取消静音");
    }
    if let Some(name) = en_label.strip_suffix(": Toggle Mute") {
        return format!("{name}：切换静音");
    }
    if let Some(name) = en_label.strip_suffix(": Push-to-Mute") {
        return format!("{name}：按键静音");
    }
    if let Some(name) = en_label.strip_suffix(": Push-to-Talk") {
        return format!("{name}：按键说话");
    }
    tr(lang, en_label).to_owned()
}

/// Translates a capture target or audio device option label (preserving user device names while
/// translating `[Saved] ...` / `[Saved Device] ...` prefixes and standard fallbacks).
#[must_use]
pub fn tr_target_label(lang: UiLanguage, label: &str) -> String {
    if !lang.is_zh() {
        return label.to_owned();
    }
    if let Some(rest) = label.strip_prefix("[Saved Device] ") {
        return format!("[已保存设备] {rest}");
    }
    if let Some(rest) = label.strip_prefix("[Saved] ") {
        return format!("[已保存] {rest}");
    }
    if let Some(rest) = label.strip_suffix(" (Saved / Offline)") {
        return format!("{rest}（已保存 / 离线）");
    }
    tr(lang, label).to_owned()
}

/// Translates a background clip compressor phase status string.
#[must_use]
pub fn tr_clip_phase(lang: UiLanguage, phase: &str) -> String {
    if !lang.is_zh() {
        return phase.to_owned();
    }
    let translated = tr(lang, phase);
    if !std::ptr::eq(translated, phase) {
        return translated.to_owned();
    }
    if phase.starts_with("Pass ") {
        return phase
            .replace("Pass ", "第 ")
            .replace(" encoding...", " 遍编码中...");
    }
    phase.to_owned()
}

/// Translates a static English UI string into `lang` (zero allocations; falls back to `en`).
#[must_use]
pub fn tr<'a>(lang: UiLanguage, en: &'a str) -> &'a str {
    if !lang.is_zh() {
        return en;
    }

    match en {
        // =====================================================================
        // Common Actions, Buttons, Statuses & Generic Labels
        // =====================================================================
        "OK" => "确定",
        "Cancel" => "取消",
        "Apply" => "应用",
        "Close" => "关闭",
        "Reset" => "重置",
        "Defaults" => "恢复默认",
        "Restore Defaults" => "恢复默认设置",
        "Save" => "保存",
        "Add" => "添加",
        "Add..." => "添加...",
        "Remove" => "移除",
        "Rename" => "重命名",
        "Duplicate" => "复制副本",
        "Copy" => "复制",
        "Clear" => "清除",
        "Browse" => "浏览",
        "Browse..." => "浏览...",
        "Enable" => "启用",
        "Disable" => "禁用",
        "Disabled" => "已禁用",
        "Default" => "默认",
        "None" => "无",
        "(None)" => "（无）",
        "Auto" => "自动",
        "Automatic" => "自动",
        "Auto-Detect" => "自动检测",
        "Custom" => "自定义",
        "Custom..." => "自定义...",
        "Standard" => "标准",
        "Simple" => "简单",
        "Advanced" => "高级",
        "Normal" => "正常",
        "Low" => "低",
        "Medium" => "中",
        "High" => "高",
        "Slow" => "慢",
        "Fast" => "快",
        "Fastest" => "最快",
        "Start" => "开始",
        "Stop" => "停止",
        "Pause" => "暂停",
        "Resume" => "继续",
        "Play" => "播放",
        "Restart" => "重新开始",
        "Prev" => "上一张",
        "Next" => "下一步",
        "Back" => "上一步",
        "Refresh" => "刷新",
        "Show" => "显示",
        "Hide" => "隐藏",
        "Unhide" => "取消隐藏",
        "Unhide All" => "全部取消隐藏",
        "Pin" => "置顶固定",
        "Unpin" => "取消固定",
        "Active" => "活动中",
        "Inactive" => "未激活",
        "Live" => "直播中",
        "Recording" => "录制",
        "Paused" => "已暂停",
        "(PAUSED)" => "（已暂停）",
        "Reconnecting" => "正在重连",
        "Yes" => "是",
        "No" => "否",
        "On" => "开",
        "Off" => "关",
        "Any" => "任意",
        "All" => "全部",
        "N/A" => "无",
        "Invalid FPS" => "无效帧率",
        "Later" => "稍后",
        "Working..." => "处理中...",
        "Properties" => "属性",
        "Filters" => "滤镜",
        "Settings" => "设置",
        "Settings..." => "设置...",
        "Exit" => "退出",
        "Name:" => "名称：",
        "Type:" => "类型：",
        "Mode:" => "模式：",
        "FPS:" => "帧率：",
        "None found" => "未找到",
        "RMS" => "均方根 (RMS)",
        "Path" => "路径",
        "Status" => "状态",
        "Action" => "操作",
        "Source" => "来源",
        "Property" => "属性",
        "Presets" => "预设",
        "Presets:" => "预设：",
        "Width" => "宽度",
        "Height" => "高度",
        "Left" => "左",
        "Right" => "右",
        "Top" => "上",
        "Bottom" => "下",
        "Center" => "居中",
        "Floating" => "浮动",
        "Left:" => "左：",
        "Right:" => "右：",
        "Top:" => "上：",
        "Bottom:" => "下：",
        "L" => "左",
        "R" => "右",
        "W:" => "宽：",
        "H:" => "高：",
        "X: " => "X：",
        "Y: " => "Y：",
        "W: " => "宽：",
        "H: " => "高：",
        "Unknown" => "未知",
        "Mono" => "单声道",
        "Stereo" => "立体声",

        // =====================================================================
        // Docks & Main Window Chrome (state.rs, app.rs)
        // =====================================================================
        "Scenes" => "场景",
        "Sources" => "来源",
        "Audio Mixer" => "混音器",
        "Scene Transitions" => "场景转场特效",
        "Controls" => "控件",
        "Stats" => "统计",
        "Move dock to next area" => "将停靠窗口移至下一区域",
        "Close dock" => "关闭停靠窗口",
        "ROBS Studio ready" => "ROBS Studio 已就绪",

        // =====================================================================
        // Menu Bar (menubar.rs)
        // =====================================================================
        "File" => "文件",
        "Edit" => "编辑",
        "View" => "视图",
        "Docks" => "停靠窗口",
        "Profile" => "配置文件",
        "Scene Collection" => "场景集合",
        "Tools" => "工具",
        "Help" => "帮助",
        "Click to review and install the latest ROBS Studio update" => "点击查看并安装最新 ROBS Studio 更新",

        // File menu
        "Show Recordings" => "显示录像",
        "Remux Recordings..." => "录像转封装...",
        "Compress Clip to Target Size..." => "按目标大小压缩视频片段...",
        "Show Settings Folder" => "显示配置文件夹",
        "Show Profile Folder" => "显示配置文件文件夹",
        "Import Legacy OBS Settings..." => "导入旧版 OBS 设置...",
        "Save Scene Collection" => "保存场景集合",
        "Scene collection saved" => "场景集合已保存",

        // Edit menu
        "Undo" => "撤销",
        "Redo" => "重做",
        "Paste (Reference)" => "粘贴（引用）",
        "Paste (Duplicate)" => "粘贴（副本）",
        "Copy Filters" => "复制滤镜",
        "Paste Filters" => "粘贴滤镜",
        "Transform" => "变换",
        "Edit Transform..." => "编辑变换...",
        "Copy Transform" => "复制变换",
        "Paste Transform" => "粘贴变换",
        "Reset Transform" => "重置变换",
        "Rotate 90 degrees CW" => "顺时针旋转 90°",
        "Rotate 90 degrees CCW" => "逆时针旋转 90°",
        "Rotate 180 degrees" => "旋转 180°",
        "Flip Horizontal" => "水平翻转",
        "Flip Vertical" => "垂直翻转",
        "Fit to screen" => "适应屏幕",
        "Stretch to screen" => "拉伸至屏幕",
        "Center to screen" => "居中到屏幕",
        "Center Horizontally" => "水平居中",
        "Center Vertically" => "垂直居中",
        "Order" => "顺序",
        "Move Up" => "上移",
        "Move Down" => "下移",
        "Move to Top" => "移至顶部",
        "Move to Bottom" => "移至底部",
        "Preview Scaling" => "预览缩放",
        "Scale to Window" => "缩放至窗口",
        "Zoom In" => "放大",
        "Zoom Out" => "缩小",
        "Reset Zoom" => "重置缩放",
        "Lock Preview" => "锁定预览",
        "Preview locked" => "预览已锁定",
        "Preview unlocked" => "预览已解锁",
        "Advanced Audio Properties" => "高级音频属性",

        // View & Docks menus
        "Reset UI" => "重置界面",
        "UI layout reset to defaults" => "界面布局已重置为默认",
        "Fullscreen Interface (F11)" => "全屏界面 (F11)",
        "Always On Top" => "窗口置顶",
        "Window pinned Always On Top" => "已开启窗口置顶",
        "Window Always On Top disabled" => "已关闭窗口置顶",
        "Toolbars" => "工具栏",
        "Source Toolbar" => "来源工具栏",
        "Dock Toolbars" => "停靠窗口工具栏",
        "Status Bar" => "状态栏",
        "Source Icons" => "来源图标",
        "Scene List Mode" => "场景列表模式",
        "List" => "列表",
        "Grid" => "网格",
        "List Mode" => "列表模式",
        "Grid Mode" => "网格模式",
        "Safe Areas" => "安全区域",
        "Spacing Helpers" => "间距辅助线",
        "Open Multiview (Window)" => "打开多视图（窗口）",
        "Reset Docks" => "重置停靠窗口",
        "Dock layout reset to defaults" => "停靠窗口布局已重置为默认",
        "Lock Docks" => "锁定停靠窗口",
        "Docks locked" => "停靠窗口已锁定",
        "Docks unlocked" => "停靠窗口已解锁",
        "Full-Height Docks" => "全高侧边停靠窗口",
        "Full-Height side docks enabled" => "已启用全高侧边停靠窗口",
        "Full-Height side docks disabled" => "已关闭全高侧边停靠窗口",

        // Profile & Scene Collection menus
        "New..." => "新建...",
        "Duplicate..." => "复制...",
        "Rename..." => "重命名...",
        "Import..." => "导入...",
        "Export..." => "导出...",
        "Import from OBS Studio..." => "从 OBS Studio 导入...",
        "Show Missing Files" => "显示缺失文件",
        "Save Collection" => "保存集合",
        "ROBS Profile (TOML)" => "ROBS 配置文件 (TOML)",
        "ROBS Scene Collection (JSON)" => "ROBS 场景集合 (JSON)",
        "Add Profile" => "新建配置文件",
        "Duplicate Profile" => "复制配置文件",
        "Rename Profile" => "重命名配置文件",
        "New Scene Collection" => "新建场景集合",
        "Duplicate Scene Collection" => "复制场景集合",
        "Rename Scene Collection" => "重命名场景集合",
        "Profile Name:" => "配置文件名称：",
        "New Profile Name:" => "新配置文件名称：",
        "Scene Collection Name:" => "场景集合名称：",
        "New Scene Collection Name:" => "新场景集合名称：",

        // Tools & Help menus
        "Auto-Configuration Wizard..." => "自动配置向导...",
        "Output Timer..." => "输出计时器...",
        "Automatic Scene Switcher..." => "自动场景切换器...",
        "WebSocket Server Settings..." => "WebSocket 服务器设置...",
        "Stop WebSocket Server" => "停止 WebSocket 服务器",
        "Start WebSocket Server" => "启动 WebSocket 服务器",
        "WebSocket server stopped" => "WebSocket 服务器已停止",
        "Start MCP Server (AI Control)" => "启动 MCP 服务器（AI 控制）",
        "MCP server stopped" => "MCP 服务器已停止",
        "Copy MCP Bearer Token" => "复制 MCP Bearer 令牌",
        "MCP Bearer token copied to clipboard" => "已复制 MCP Bearer 令牌到剪贴板",
        "Reset Telemetry Stats" => "重置统计数据",
        "Telemetry stats reset" => "统计数据已重置",
        "Help Portal" => "帮助门户",
        "Visit Website" => "访问官方网站",
        "Log Files" => "日志文件",
        "Show Log Files" => "显示日志文件",
        "View Current Log" => "查看当前日志",
        "Check for Updates..." => "检查更新...",
        "About ROBS" => "关于 ROBS",

        // Transform / Order / Clipboard / Fullscreen statuses
        "Transform reset" => "已重置变换",
        "Rotated 90 deg CW" => "已顺时针旋转 90°",
        "Rotated 90 deg CCW" => "已逆时针旋转 90°",
        "Rotated 180 deg" => "已旋转 180°",
        "Flipped horizontally" => "已水平翻转",
        "Flipped vertically" => "已垂直翻转",
        "Fit to Screen" => "适应屏幕",
        "Stretched to screen" => "已拉伸至屏幕",
        "Stretch to Screen" => "拉伸至屏幕",
        "Centered to screen" => "已居中到屏幕",
        "Center to Screen" => "居中到屏幕",
        "Centered horizontally" => "已水平居中",
        "Centered vertically" => "已垂直居中",
        "Rotate 90 deg CW" => "顺时针旋转 90°",
        "Rotate 90 deg CCW" => "逆时针旋转 90°",
        "Rotate 180 deg" => "旋转 180°",
        "Copied transform" => "已复制变换",
        "Pasted transform" => "已粘贴变换",
        "Source has no filters to copy" => "该来源没有可复制的滤镜",
        "Entered fullscreen interface" => "已进入全屏界面",
        "Exited fullscreen interface" => "已退出全屏界面",
        "Moved source up" => "已上移来源",
        "Moved source down" => "已下移来源",
        "Moved source to top" => "已将来源移至顶部",
        "Moved source to bottom" => "已将来源移至底部",

        // =====================================================================
        // Controls Dock (docks/controls.rs)
        // =====================================================================
        "Start Streaming" => "开始推流",
        "Stop Streaming" => "停止推流",
        "Start Recording" => "开始录制",
        "Stop Recording" => "停止录制",
        "Stopping Recording..." => "正在停止录制...",
        "Start Replay Buffer" => "启动回放缓存",
        "Stop Replay Buffer" => "停止回放缓存",
        "Save Replay Buffer to Disk" => "将回放缓存保存到磁盘",
        "Start Virtual Camera" => "启动虚拟摄像机",
        "Stop Virtual Camera" => "停止虚拟摄像机",
        "Virtual Camera Settings" => "虚拟摄像机设置",
        "Studio Mode" => "工作室模式",
        "Streaming started" => "已开始推流",
        "Streaming stopped" => "已停止推流",
        "Replay Buffer started" => "已启动回放缓存",
        "Replay Buffer stopped" => "已停止回放缓存",

        // =====================================================================
        // Stats Dock (docks/stats.rs)
        // =====================================================================
        "CPU Usage" => "CPU 占用",
        "Memory Usage" => "内存占用",
        "Disk Space Available" => "可用磁盘空间",
        "FPS" => "帧率 (FPS)",
        "Avg Render Time (ms)" => "平均渲染耗时 (ms)",
        "Missed Frames (Render Lag)" => "因渲染延迟错过的帧",
        "Skipped Frames (Encode Lag)" => "因编码延迟跳过的帧",
        "Output" => "输出",
        "Dropped Frames" => "丢帧",
        "Data Sent (MiB)" => "已发送数据 (MiB)",
        "Bitrate (kb/s)" => "码率 (kb/s)",
        "Streaming" => "推流",

        // =====================================================================
        // Scenes Dock (docks/scenes.rs)
        // =====================================================================
        "Add Scene" => "添加场景",
        "Remove Selected Scene" => "移除选中的场景",
        "Scene Filters" => "场景滤镜",
        "Move Scene Up" => "上移场景",
        "Move Scene Down" => "下移场景",
        "Transition Override" => "转场特效覆盖",
        "Set Scene Transition Override" => "设置场景转场覆盖",
        "Cleared scene transition override" => "已清除场景转场覆盖",

        // =====================================================================
        // Sources Dock & Source Types (docks/sources.rs, robs-sources)
        // =====================================================================
        "Application Audio Capture (BETA)" => "应用程序音频采集（测试版）",
        "Application Audio Capture" => "应用程序音频采集",
        "Audio Input Capture" => "音频输入采集",
        "Audio Output Capture" => "音频输出采集",
        "Browser" => "浏览器",
        "Color Source" => "色源",
        "Display Capture" => "显示器采集",
        "Game Capture" => "游戏采集",
        "Image" => "图像",
        "Image Slide Show" => "图像幻灯片放映",
        "Media Source" => "媒体源",
        "Scene" => "场景",
        "Text (GDI+)" => "文本 (GDI+)",
        "Text" => "文本",
        "Video Capture Device" => "视频采集设备",
        "Window Capture" => "窗口采集",
        "Group" => "分组",
        "Test Pattern" => "测试图",

        // Source descriptions from robs-sources
        "Solid RGBA color rectangle with configurable width and height." => "可自定义宽高的纯色 RGBA 矩形源。",
        "Generates a solid RGBA color rectangle with configurable dimensions." => "生成可自定义尺寸的纯色 RGBA 矩形。",
        "Static or animated GIF image source with optional file hot-reloading." => "静态图片或动态 GIF 图像源，支持文件热重载。",
        "Multi-image slideshow with configurable playback modes and transitions." => "多图幻灯片放映源，支持多种播放模式和转场。",
        "Pure-Rust text renderer with outlines, drop shadow, gradients, wrapping, and file watch." => "纯 Rust 文本渲染器，支持描边、阴影、渐变、换行与文件监听。",
        "Deterministic SMPTE color bars, checkerboard, and moving test pattern generator." => "SMPTE 彩条、棋盘格与动态测试图生成器。",
        "Renders an SMPTE HD color-bar pattern with optional motion overlay and stereo sine tone." => "渲染 SMPTE 高清彩条测试图，支持动态扫描线与立体声正弦测试音。",
        "Controllable local or remote media playback source with transport state." => "可控制播放状态的本地或网络媒体播放源。",
        "Controllable local media playback source with pure-Rust audio decoding and transport state machine." => "纯 Rust 解码的本地媒体播放源，支持完整播放控制。",

        // Sources dock labels & menus
        "No active scene" => "无活动场景",
        "No sources in this scene.\nClick '+' below or right-click to add one." => "当前场景中没有来源。\n点击下方的“+”或右键点击以添加来源。",
        "Expand Group" => "展开分组",
        "Collapse Group" => "折叠分组",
        "Unlock Source" => "解锁来源",
        "Lock Source" => "锁定来源",
        "Hide Source" => "隐藏来源",
        "Show Source" => "显示来源",
        "Group Selected Items" => "将选中项分组",
        "Ungroup" => "取消分组",
        "Ungroup Items" => "取消分组",
        "Ungrouped items" => "已取消分组",
        "Set Color" => "设置颜色标签",
        "Set Source Color" => "设置来源颜色",
        "Color 1 (Red)" => "颜色 1（红）",
        "Color 2 (Orange)" => "颜色 2（橙）",
        "Color 3 (Yellow)" => "颜色 3（黄）",
        "Color 4 (Green)" => "颜色 4（绿）",
        "Color 5 (Blue)" => "颜色 5（蓝）",
        "Color 6 (Purple)" => "颜色 6（紫）",
        "Color 7 (Pink)" => "颜色 7（粉）",
        "Color 8 (Gray)" => "颜色 8（灰）",
        "Hide in Mixer" => "在混音器中隐藏",
        "Scale Filtering" => "缩放过滤",
        "Change Scale Filtering" => "更改缩放过滤",
        "Set Scale Filtering" => "设置缩放过滤",
        "Point" => "点采样 (Point)",
        "Bicubic" => "双三次 (Bicubic)",
        "Bilinear" => "双线性 (Bilinear)",
        "Area" => "区域 (Area)",
        "Lanczos" => "Lanczos",
        "Blending Mode" => "混合模式",
        "Change Blending Mode" => "更改混合模式",
        "Set Blending Mode" => "设置混合模式",
        "Additive" => "叠加 (Additive)",
        "Subtract" => "减去 (Subtract)",
        "Screen" => "滤色 (Screen)",
        "Multiply" => "正片叠底 (Multiply)",
        "Lighten" => "变亮 (Lighten)",
        "Darken" => "变暗 (Darken)",
        "Blending Method" => "混合方式",
        "Change Blending Method" => "更改混合方式",
        "Set Blending Method" => "设置混合方式",
        "SRGB Off" => "关闭 sRGB",
        "Deinterlacing" => "去隔行",
        "Set Deinterlacing" => "设置去隔行",
        "Discard" => "丢弃 (Discard)",
        "Retro" => "复古 (Retro)",
        "Blend" => "混合 (Blend)",
        "Blend 2x" => "混合 2x",
        "Linear" => "线性 (Linear)",
        "Linear 2x" => "线性 2x",
        "Yadif" => "Yadif",
        "Yadif 2x" => "Yadif 2x",
        "Screenshot (Source)" => "截图（来源）",
        "Screenshot (Preview)" => "截图（预览）",
        "Add Source" => "添加来源",
        "Remove Selected Source(s)" => "移除选中的来源",
        "Open Source Properties" => "打开来源属性",
        "Move Source Up" => "上移来源",
        "Move Source Down" => "下移来源",

        // =====================================================================
        // Audio Mixer Dock (docks/mixer.rs)
        // =====================================================================
        "Monitor Off" => "关闭监听",
        "Monitor Only (mute output)" => "仅监听（静音输出）",
        "Monitor and Output" => "监听并输出",
        "No audio sources in the current scene collection." => "当前场景集合中没有音频来源。",
        "Volume is locked" => "音量已锁定",
        "Double-click to reset to 0.0 dB" => "双击重置为 0.0 dB",
        "Volume locked - unlock from menu" => "音量已锁定，请在菜单中解锁",
        "Muted (Warning: not assigned to any output track) - click to unmute" => "已静音（警告：未分配到任何输出音轨）— 点击取消静音",
        "Muted - click to unmute" => "已静音 — 点击取消静音",
        "Warning: not assigned to any audio track - click to mute" => "警告：未分配到任何音轨 — 点击静音",
        "Click to mute source" => "点击静音此来源",
        "Audio Monitoring: Monitor Off — click to switch to Monitor Only" => "音频监听：已关闭 — 点击切换为仅监听",
        "Audio Monitoring: Monitor Only (mute output) — click to switch to Monitor and Output" => "音频监听：仅监听（静音输出）— 点击切换为监听并输出",
        "Audio Monitoring: Monitor and Output — click to turn monitoring off" => "音频监听：监听并输出 — 点击关闭监听",
        "Source mixer options" => "来源混音选项",
        "Audio Monitoring" => "音频监听",
        "Unlock Volume" => "解锁音量",
        "Lock Volume" => "锁定音量",
        "Horizontal Layout" => "水平布局",
        "Vertical Layout" => "垂直布局",
        "Audio Mixer Options" => "混音器选项",

        // =====================================================================
        // Scene Transitions Dock (docks/transitions.rs)
        // =====================================================================
        "Cut" => "切换 (Cut)",
        "Fade" => "淡出 (Fade)",
        "Swipe" => "划像 (Swipe)",
        "Slide" => "滑动 (Slide)",
        "Fade to Color" => "淡出至颜色",
        "Luma Wipe" => "亮度擦除",
        "Stinger" => "毒刺 (Stinger)",
        "Transition Properties & Options" => "转场属性与选项",
        "Remove Selected Transition" => "移除选中的转场",
        "Add Transition" => "添加转场",
        "Reset Duration (300 ms)" => "重置时长 (300 ms)",
        "Duration" => "持续时间",

        // =====================================================================
        // Preview Canvas, Studio Mode & Source Context Bar (preview.rs)
        // =====================================================================
        "Enable Preview" => "启用预览",
        "Preview enabled" => "已启用预览",
        "Preview disabled" => "已禁用预览",
        "Preview is currently disabled" => "预览当前已禁用",
        "Transition" => "转场",
        "Swap Scenes" => "交换预览/输出场景",
        "T-Bar" => "转场推杆",
        "Quick Transitions" => "快速转场",
        "Rotate Scene Item" => "旋转场景项",
        "Crop Scene Item" => "裁剪场景项",
        "Resize Scene Item" => "调整场景项大小",
        "Move Scene Item" => "移动场景项",
        "Nudge Scene Item" => "微调场景项位置",
        "Resize output (source size)" => "调整输出大小（匹配来源尺寸）",
        "Click to reset zoom" => "点击重置缩放",
        "No source selected" => "未选择来源",
        "LOCKED" => "已锁定",
        "Window:" => "窗口：",
        "Display:" => "显示器：",
        "Image File:" => "图像文件：",
        "No image selected" => "未选择图像",
        "Select Image File" => "选择图像文件",
        "Image Files" => "图像文件",
        "Select Color" => "选择颜色",
        "Text:" => "文本：",
        "Enter text..." => "输入文本...",
        "Device:" => "设备：",
        "URL:" => "网址 (URL)：",
        "Activate" => "激活",
        "Deactivate" => "停用",
        "Primary Display" => "主显示器",
        "(No capturable windows)" => "（无可采集窗口）",
        "(No active windows)" => "（无活动窗口）",
        "(No active audio processes)" => "（无活动音频进程）",
        "Capture any fullscreen application" => "采集任何全屏应用程序",
        "Capture specific window" => "采集特定窗口",
        "Capture foreground window with hotkey" => "通过热键采集前景窗口",

        // =====================================================================
        // Updater Dialog (updater.rs)
        // =====================================================================
        "ROBS Studio Updates" => "ROBS Studio 更新",
        "Download & Install" => "下载并安装",
        "View on GitHub" => "在 GitHub 上查看",
        "Retry Download" => "重试下载",
        "Open Release Page" => "打开发布页面",
        "Retry Check" => "重试检查",
        "Check Again" => "重新检查",
        "Click \"Check Again\" to query GitHub Releases for updates." => "点击“重新检查”从 GitHub Releases 查询更新。",
        "Checking GitHub Releases for updates..." => "正在从 GitHub Releases 检查更新...",
        "ROBS Studio is up to date." => "ROBS Studio 已是最新版本。",
        "ROBS Studio is up to date" => "ROBS Studio 已是最新版本",
        "What's New" => "更新内容",
        "The update will be verified before replacing the installed executable." => "替换已安装的可执行文件前将验证更新包完整性。",
        "Applying update..." => "正在应用更新...",
        "Update Failed" => "更新失败",
        "No release notes were provided for this release." => "此版本未提供更新日志。",
        "Update installed; restarting ROBS Studio..." => "更新已安装，正在重启 ROBS Studio...",
        "Update worker stopped unexpectedly." => "更新后台任务意外终止。",
        "Unknown size" => "未知大小",

        // =====================================================================
        // Settings Dialog — Tabs, General, Appearance, Stream, Output, Audio,
        // Video, Hotkeys, Accessibility, Advanced (dialogs/settings.rs)
        // =====================================================================
        "General" => "通用",
        "Appearance" => "外观",
        "Stream" => "推流",
        "Audio" => "音频",
        "Video" => "视频",
        "Hotkeys" => "热键",
        "Accessibility" => "辅助功能",
        "Settings saved" => "设置已保存",

        // General tab
        "Language:" => "语言：",
        "Open Stats dialog on startup" => "启动时打开统计窗口",
        "Hide OBS windows from screen capture" => "在屏幕采集中隐藏 ROBS 窗口",
        "Updates" => "更新",
        "Update Channel:" => "更新通道：",
        "Stable (Default)" => "稳定版（默认）",
        "Beta" => "测试版 (Beta)",
        "Release Candidate (RC)" => "候选发布版 (RC)",
        "Automatically check for updates on startup" => "启动时自动检查更新",
        "Show confirmation dialog when starting streams" => "开始推流时显示确认对话框",
        "Show confirmation dialog when stopping streams" => "停止推流时显示确认对话框",
        "Show confirmation dialog when stopping recordings" => "停止录制时显示确认对话框",
        "Automatically record when streaming" => "推流时自动录制",
        "Keep recording when stream stops" => "推流停止时保持录制",
        "Automatically start replay buffer when streaming" => "推流时自动启动回放缓存",
        "Keep replay buffer active when stream stops" => "推流停止时保持回放缓存运行",
        "Source Alignment Snapping" => "来源对齐吸附",
        "Enable Snapping" => "启用吸附",
        "Snap Sensitivity:" => "吸附灵敏度：",
        "Snap Sources to edge of screen" => "吸附来源到屏幕边缘",
        "Snap Sources to other Sources" => "吸附来源到其他来源",
        "Snap Sources to horizontal and vertical center" => "吸附来源到水平和垂直中心线",
        "Projectors" => "投影仪",
        "Hide cursor over projectors" => "在投影仪上隐藏鼠标指针",
        "Make projectors always on top" => "使投影仪窗口始终置顶",
        "Save projectors on exit" => "退出时保存投影仪状态",
        "Close existing projectors when opening new" => "打开新投影仪时关闭现有投影仪",
        "System Tray" => "系统托盘",
        "Minimize to system tray when started" => "启动时最小化到系统托盘",
        "Always minimize to system tray instead of task bar" => "始终最小化到系统托盘而非任务栏",
        "Preview" => "预览",
        "Hide overflow" => "隐藏溢出区域",
        "Always show overflow" => "始终显示溢出区域",
        "Show overflow even when source is invisible" => "即使来源不可见也显示溢出区域",
        "Draw safe areas" => "绘制安全区域",
        "Draw spacing helpers" => "绘制间距辅助线",
        "Importers" => "导入器",
        "Search known locations automatically when importing collections" => "导入集合时自动搜索已知位置",
        "Transition to scene when double-clicked" => "双击场景时执行转场",
        "Enable portrait/vertical layout" => "启用竖屏/垂直布局",
        "Show preview/program labels" => "显示预览/输出标签",
        "Swap preview/output scenes after transitioning" => "转场后交换预览/输出场景",
        "Multiview" => "多视图",
        "Click to switch between scenes" => "点击场景卡片切换场景",
        "Show scene names" => "显示场景名称",
        "Multiview Layout:" => "多视图布局：",
        "Horizontal, Top (8 Scenes)" => "水平，顶部（8 个场景）",
        "Horizontal, Bottom (8 Scenes)" => "水平，底部（8 个场景）",
        "Vertical, Left (8 Scenes)" => "垂直，左侧（8 个场景）",
        "Vertical, Right (8 Scenes)" => "垂直，右侧（8 个场景）",
        "Horizontal, Top (24 Scenes)" => "水平，顶部（24 个场景）",
        "Horizontal, Top (18 Scenes)" => "水平，顶部（18 个场景）",
        "Scenes Only (9 Scenes)" => "仅场景（9 个场景）",
        "Scenes Only (16 Scenes)" => "仅场景（16 个场景）",
        "Scenes Only (25 Scenes)" => "仅场景（25 个场景）",
        "Scenes Only (4 Scenes)" => "仅场景（4 个场景）",

        // Appearance tab
        "Theme:" => "主题：",
        "Style:" => "样式：",
        "Density:" => "界面密度：",
        "Font Scale:" => "字体缩放：",
        "Workspace Chrome" => "工作区界面元素",
        "Show Source Icons" => "显示来源图标",
        "Show Source Context Bar" => "显示来源上下文工具栏",
        "Show Status Bar" => "显示状态栏",
        "Show Dock Toolbars" => "显示停靠窗口工具栏",
        "Dark" => "深色",
        "Grey" => "灰色",
        "Light" => "浅色",
        "System" => "跟随系统",
        "Classic" => "经典",
        "Compact" => "紧凑",
        "Comfortable" => "宽松",

        // Stream tab
        "Streaming Destination" => "推流目标",
        "Service:" => "服务：",
        "Server:" => "服务器：",
        "Select server..." => "选择服务器...",
        "Custom Server URL:" => "自定义服务器地址：",
        "Stream Key:" => "推流码：",
        "Paste stream key..." => "粘贴推流码...",
        "Use authentication" => "使用身份验证",
        "Username:" => "用户名：",
        "Password:" => "密码：",
        "Ignore streaming service setting recommendations" => "忽略推流服务设置建议",
        "Enable Bandwidth Test Mode (Twitch)" => "启用带宽测试模式 (Twitch)",
        "Twitch Chat Add-ons:" => "Twitch 聊天扩展：",
        "Multitrack Video (Enhanced Broadcasting)" => "多轨道视频（增强广播）",
        "Enable Enhanced Broadcasting" => "启用增强广播",
        "Maximum Streaming Bandwidth:" => "最大推流带宽：",
        "Maximum Video Tracks:" => "最大视频轨数：",
        "WHIP Simulcast" => "WHIP 联播 (Simulcast)",
        "Simulcast Layers:" => "联播层数：",
        "(1 = single layer, 2-4 = multi-layer WebRTC simulcast)" => "（1 = 单层，2-4 = 多层 WebRTC 联播）",

        // Output tab
        "Output Mode:" => "输出模式：",
        "Video Bitrate:" => "视频码率：",
        "Video Encoder:" => "视频编码器：",
        "Audio Bitrate:" => "音频码率：",
        "Audio Encoder:" => "音频编码器：",
        "Enable Advanced Encoder Settings" => "启用高级编码器设置",
        "Encoder Preset:" => "编码器预设：",
        "Custom Encoder Settings:" => "自定义编码器设置：",
        "Enable Twitch VOD Track (Track 2)" => "启用 Twitch VOD 音轨（音轨 2）",
        "Recording Path:" => "录像路径：",
        "Default recordings directory" => "默认录像目录",
        "Generate File Name without Space" => "生成不含空格的文件名",
        "Recording Quality:" => "录像质量：",
        "Recording Format:" => "录像格式：",
        "Audio Tracks:" => "音轨：",
        "Custom Muxer Settings:" => "自定义封装器设置：",
        "Replay Buffer" => "回放缓存",
        "Enable Replay Buffer" => "启用回放缓存",
        "Maximum Replay Time:" => "最大回放时长：",
        "Maximum Memory:" => "最大内存占用：",
        "Filename Prefix:" => "文件名前缀：",
        "Filename Suffix:" => "文件名后缀：",
        "Same as stream" => "与推流相同",
        "High Quality, Medium File Size" => "高质量，中等文件大小",
        "Indistinguishable Quality, Large File Size" => "无差别画质，较大文件大小",
        "Lossless Quality, Tremendously Large File Size" => "无损画质，极大文件大小",
        "Software (x264)" => "软件 (x264)",
        "Hardware (NVENC, H.264)" => "硬件 (NVENC, H.264)",
        "Hardware (NVENC, HEVC)" => "硬件 (NVENC, HEVC)",
        "Hardware (NVENC, AV1)" => "硬件 (NVENC, AV1)",
        "Hardware (QSV, H.264)" => "硬件 (QSV, H.264)",
        "Hardware (AMF, H.264)" => "硬件 (AMF, H.264)",
        "Hybrid MP4 (.mp4)" => "混合 MP4 (.mp4)",
        "Fragmented MP4 (.mp4)" => "分段 MP4 (.mp4)",
        "Hybrid MOV (.mov)" => "混合 MOV (.mov)",
        "Fragmented MOV (.mov)" => "分段 MOV (.mov)",
        "Matroska Video (.mkv)" => "Matroska 视频 (.mkv)",
        "MPEG-4 (.mp4)" => "MPEG-4 (.mp4)",
        "QuickTime (.mov)" => "QuickTime (.mov)",
        "Flash Video (.flv)" => "Flash 视频 (.flv)",
        "MPEG-TS (.ts)" => "MPEG-TS (.ts)",
        "HLS (.m3u8)" => "HLS (.m3u8)",
        "Streaming Settings" => "推流设置",
        "Audio Track:" => "音轨：",
        "Twitch VOD Track:" => "Twitch VOD 音轨：",
        "Rescale Output:" => "重新缩放输出：",
        "Enforce streaming service encoder settings" => "强制使用推流服务编码器设置",
        "Encoder Settings" => "编码器设置",
        "Rate Control:" => "码率控制：",
        "Lossless" => "无损 (Lossless)",
        "CQ / CRF Level:" => "CQ / CRF 质量等级：",
        "Bitrate:" => "码率：",
        "Max Bitrate:" => "最大码率：",
        "Use Custom Buffer Size:" => "使用自定义缓存大小：",
        "Keyframe Interval (0=auto):" => "关键帧间隔（0 = 自动）：",
        "Preset:" => "预设：",
        "Tuning:" => "微调：",
        "Multipass Mode:" => "多遍编码模式：",
        "Profile:" => "配置档 (Profile)：",
        "Look-ahead" => "心理视觉前瞻 (Look-ahead)",
        "Adaptive Quantization" => "自适应量化",
        "GPU:" => "GPU 索引：",
        "Max B-frames:" => "最大 B 帧数：",
        "CPU Usage Preset:" => "CPU 使用预设：",
        "Tune:" => "调优 (Tune)：",
        "Custom Encoder Options:" => "自定义编码器选项：",
        "P1: Fastest (Lowest Quality)" => "P1：最快（最低画质）",
        "P2: Faster (Lower Quality)" => "P2：较快（较低画质）",
        "P3: Fast (Low Quality)" => "P3：快（低画质）",
        "P4: Medium (Medium Quality)" => "P4：中等（中等画质）",
        "P5: Slow (Good Quality)" => "P5：慢（高画质）",
        "P6: Slower (Better Quality)" => "P6：较慢（更高画质）",
        "P7: Slowest (Best Quality)" => "P7：最慢（最高画质）",
        "High Quality" => "高质量",
        "Low Latency" => "低延迟",
        "Ultra Low Latency" => "超低延迟",
        "Single Pass" => "单遍编码",
        "Two Passes (Quarter Resolution)" => "两遍编码（四分之一分辨率）",
        "Two Passes (Full Resolution)" => "两遍编码（全分辨率）",
        "Custom Output (FFmpeg)" => "自定义输出 (FFmpeg)",
        "Recording Settings" => "录像设置",
        "Use stream encoder" => "使用推流编码器",
        "Automatic File Splitting" => "自动分段录制",
        "Enable Automatic File Splitting" => "启用自动分段录制",
        "Split by time" => "按时间分段",
        "Split by size" => "按大小分段",
        "Split manually only" => "仅手动分段",
        "Split Time:" => "分段时长：",
        "Split Size:" => "分段大小：",
        "Recording splits only when triggered manually via hotkey or Controls." => "仅在通过热键或控件手动触发时分段录制。",
        "Using the Streaming tab video encoder configuration." => "正在使用“推流”选项卡中的视频编码器配置。",
        "FFmpeg Output Type:" => "FFmpeg 输出类型：",
        "Output to File" => "输出到文件",
        "Output to URL" => "输出到 URL",
        "File Path:" => "文件路径：",
        "File Path or URL:" => "文件路径或 URL：",
        "Output folder or udp:// / rtmp:// URL" => "输出文件夹或 udp:// / rtmp:// 地址",
        "Container Format:" => "容器格式：",
        "Muxer Settings (if any):" => "封装器设置（可选）：",
        "Keyframe interval (frames):" => "关键帧间隔（帧）：",
        "Default (e.g. hevc_nvenc, h264_nvenc, libx264)" => "默认（例如 hevc_nvenc, h264_nvenc, libx264）",
        "Video Encoder Settings:" => "视频编码器设置：",
        "Default (e.g. aac, libopus, pcm_s16le)" => "默认（例如 aac, libopus, pcm_s16le）",
        "Audio Encoder Settings:" => "音频编码器设置：",
        "Per-Track Audio Bitrates & Names" => "分音轨码率与名称",
        "Track" => "音轨",
        "Audio Bitrate" => "音频码率",
        "Track Name" => "音轨名称",

        // Audio tab
        "Sample Rate:" => "采样率：",
        "Channels:" => "声道：",
        "Global Audio Devices" => "全局音频设备",
        "Refresh Devices" => "刷新设备",
        "Desktop Audio:" => "桌面音频：",
        "Desktop Audio 2:" => "桌面音频 2：",
        "Mic/Auxiliary Audio:" => "麦克风/辅助音频：",
        "Mic/Auxiliary Audio 2:" => "麦克风/辅助音频 2：",
        "Mic/Auxiliary Audio 3:" => "麦克风/辅助音频 3：",
        "Mic/Auxiliary Audio 4:" => "麦克风/辅助音频 4：",
        "Meters" => "音量表",
        "Decay Rate:" => "衰减速率：",
        "Fast (23.53 dB/s)" => "快 (23.53 dB/s)",
        "Medium (11.76 dB/s)" => "中 (11.76 dB/s)",
        "Slow (8.57 dB/s)" => "慢 (8.57 dB/s)",
        "Peak Meter Type:" => "峰值表类型：",
        "Sample Peak" => "采样峰值",
        "True Peak (Higher CPU)" => "真实峰值（CPU 占用较高）",
        "Monitoring Device:" => "监听设备：",
        "Disable Windows audio ducking" => "禁用 Windows 音频自动衰减",
        "Low Latency Audio Buffering Mode" => "低延迟音频缓冲模式",

        // Video tab
        "Video Resolution & Frame Rate" => "视频分辨率与帧率",
        "Base (Canvas) Resolution:" => "基础（画布）分辨率：",
        "Output (Scaled) Resolution:" => "输出（缩放）分辨率：",
        "Downscale Filter:" => "缩小方法：",
        "Bilinear (Fastest, blurry if scaling)" => "双线性（最快，但缩放后较模糊）",
        "Area (Weighted sum, 4/6/9 samples)" => "区域（加权平均，4/6/9 采样）",
        "Bicubic (Sharpened scaling, 16 samples)" => "双三次（锐化缩放，16 采样）",
        "Lanczos (Sharpened scaling, 36 samples)" => "Lanczos（锐化缩放，36 采样）",
        "Common FPS Values" => "常用帧率值",
        "Integer FPS Value" => "整数帧率值",
        "Fractional FPS Value" => "分数帧率值",
        "Num:" => "分子：",
        "Den:" => "分母：",
        "1080x1920 (9:16 Vertical)" => "1080x1920（9:16 竖屏）",

        // Hotkeys tab
        "Pause Recording" => "暂停录制",
        "Unpause Recording" => "恢复录制",
        "Toggle Pause Recording" => "切换暂停/恢复录制",
        "Save Replay Buffer" => "保存回放缓存",
        "Toggle Studio Mode" => "切换工作室模式",
        "Toggle Preview" => "切换预览显示",
        "Screenshot Output" => "截取输出画面",
        "Screenshot Selected Source" => "截取选中来源",
        "Transition (Studio Mode)" => "转场（工作室模式）",
        "Filter:" => "筛选：",
        "Search action name or key..." => "搜索操作名称或按键...",
        "Clear Filter" => "清除筛选",
        "Press key... (Esc)" => "请按键... (Esc 取消)",
        "Filter by Hotkey" => "按热键筛选",
        "Clear key filter" => "清除热键筛选",
        "Click any hotkey slot to record a key chord (Esc cancels, Backspace clears slot)." => "点击任意热键槽位录入组合键（Esc 取消，Backspace 清除）。",
        "No hotkey bindings match the current filter." => "没有匹配当前筛选条件的热键绑定。",
        "General / Outputs" => "通用 / 输出",
        "Transitions" => "转场特效",
        "Key Binding(s)" => "按键绑定",
        "[Conflict]" => "[冲突]",
        "Press keys..." => "请按下按键...",
        "Unbound" => "未绑定",
        "Remove this binding" => "移除此绑定",
        "Add additional key binding" => "添加附加按键绑定",

        // Accessibility tab
        "Colors" => "颜色",
        "Use different colors" => "使用自定义颜色",
        "Color Preset:" => "颜色预设：",
        "Color Blind" => "色盲友好",
        "Reset to Default" => "恢复默认",
        "Source Borders" => "来源边框",
        "Select:" => "选中：",
        "Crop:" => "裁剪：",
        "Hover:" => "悬停：",
        "Audio Mixer (Inactive)" => "混音器（非活动）",
        "Volume Meter Nominal:" => "音量表正常区域：",
        "Volume Meter Warning:" => "音量表警告区域：",
        "Volume Meter Peak:" => "音量表峰值区域：",
        "Audio Mixer (Active)" => "混音器（活动）",
        "Active Volume Meter Nominal:" => "活动音量表正常区域：",
        "Active Volume Meter Warning:" => "活动音量表警告区域：",
        "Active Volume Meter Peak:" => "活动音量表峰值区域：",

        // Advanced tab
        "Process Priority:" => "进程优先级：",
        "Above Normal" => "高于正常",
        "Below Normal" => "低于正常",
        "Idle" => "空闲",
        "Confirm when exiting while outputs are active" => "输出活动时退出前确认",
        "Renderer:" => "渲染器：",
        "wgpu (Auto)" => "wgpu（自动）",
        "Color Format:" => "色彩格式：",
        "NV12 (8-bit, 4:2:0, 2 planes)" => "NV12（8 位，4:2:0，双平面）",
        "I420 (8-bit, 4:2:0, 3 planes)" => "I420（8 位，4:2:0，三平面）",
        "I444 (8-bit, 4:4:4, 3 planes)" => "I444（8 位，4:4:4，三平面）",
        "RGBA (8-bit, packed)" => "RGBA（8 位，打包）",
        "BGRA (8-bit, packed)" => "BGRA（8 位，打包）",
        "P010 (10-bit, 4:2:0, 2 planes)" => "P010（10 位，4:2:0，双平面）",
        "I010 (10-bit, 4:2:0, 3 planes)" => "I010（10 位，4:2:0，三平面）",
        "P216 (16-bit, 4:2:2, 2 planes)" => "P216（16 位，4:2:2，双平面）",
        "P416 (16-bit, 4:4:4, 2 planes)" => "P416（16 位，4:4:4，双平面）",
        "Color Space:" => "色彩空间：",
        "Rec. 709 (Extended)" => "Rec. 709（扩展）",
        "scRGB (Linear)" => "scRGB（线性）",
        "Color Range:" => "色彩范围：",
        "Limited (Partial)" => "局部 (Partial)",
        "Partial" => "局部",
        "Limited" => "局部",
        "Full" => "完整",
        "SDR White Level:" => "SDR 白电平：",
        "HDR Nominal Peak Level:" => "HDR 标称峰值亮度：",
        "Filename Formatting:" => "文件名格式：",
        "Replay Buffer Filename Prefix:" => "回放缓存文件名前缀：",
        "Replay Buffer Filename Suffix:" => "回放缓存文件名后缀：",
        "Overwrite if file exists" => "如果文件已存在则覆盖",
        "Automatically remux to mp4" => "录制结束后自动转封装为 MP4",
        "Stream Delay" => "推流延迟",
        "Duration:" => "延迟时长：",
        "Estimated Memory Usage:" => "预计内存占用：",
        "Preserve cutoff point (increase delay) when reconnecting" => "重新连接时保留断开点（会增加延迟）",
        "Automatically Reconnect" => "自动重新连接",
        "Retry Delay:" => "重试延迟：",
        "Maximum Retries:" => "最大重试次数：",
        "Network" => "网络",
        "Bind to IP:" => "绑定到 IP：",
        "0.0.0.0 (Any IPv4)" => "0.0.0.0（任意 IPv4）",
        "127.0.0.1 (Loopback)" => "127.0.0.1（本地回环）",
        "default or IP" => "default 或 IP 地址",
        "IP Family:" => "IP 协议族：",
        "IPv4 and IPv6" => "IPv4 和 IPv6",
        "IPv4 only" => "仅 IPv4",
        "IPv6 only" => "仅 IPv6",
        "Dynamically change bitrate to manage congestion" => "动态调整码率以缓解网络拥塞",
        "Enable network optimizations" => "启用网络优化",
        "Enable TCP pacing" => "启用 TCP 平滑发送",
        "Enable Browser Source Hardware Acceleration" => "启用浏览器源硬件加速",
        "Hotkey Focus Behavior:" => "热键焦点行为：",
        "Never disable hotkeys" => "永不禁用热键",
        "Disable hotkeys when main window is in focus" => "当主窗口处于焦点时禁用热键",
        "Disable hotkeys when main window is not in focus" => "当主窗口未处于焦点时禁用热键",
        "OBS WebSocket v5 Server" => "OBS WebSocket v5 服务器",
        "Enable WebSocket server" => "启用 WebSocket 服务器",
        "listening" => "正在监听",
        "Stopped" => "已停止",
        "Bind Address:" => "绑定地址：",
        "Server Port:" => "服务器端口：",
        "Authentication:" => "身份验证：",
        "Enable SHA-256 Challenge Authentication" => "启用 SHA-256 挑战身份验证",
        "Server Password:" => "服务器密码：",
        "Stop Server" => "停止服务器",
        "Start Server" => "启动服务器",
        "WebSocket server stopped." => "WebSocket 服务器已停止。",

        // =====================================================================
        // Properties Dialog & Source Property Schemas (properties.rs, robs-sources)
        // =====================================================================
        "Supported Files" => "支持的文件",
        "Files" => "文件",
        "(Select...)" => "（请选择...）",
        "Face:" => "字体：",
        "Size:" => "大小：",
        "Bold" => "粗体",
        "Italic" => "斜体",
        "Underline" => "下划线",
        "Strikeout" => "删除线",
        "Remove entry" => "移除条目",
        "Move entry down" => "下移条目",
        "Move entry up" => "上移条目",
        "Add text entry..." => "添加文本条目...",
        "File path..." => "文件路径...",
        "File path or URL..." => "文件路径或网址...",
        "Browse File..." => "浏览文件...",

        // Capture / Browser / Media properties
        "Window title must match" => "窗口标题必须匹配",
        "Match title, otherwise find window of same type" => "匹配标题，否则查找相同类型的窗口",
        "Match title, otherwise find window of same executable" => "匹配标题，否则查找同一可执行程序的窗口",
        "Mode" => "模式",
        "Window" => "窗口",
        "Window Match Priority" => "窗口匹配优先级",
        "SLI/Crossfire Capture Mode (Slow)" => "SLI/Crossfire 采集模式（较慢）",
        "Capture Cursor" => "采集鼠标指针",
        "Allow Transparency" => "允许透明",
        "Limit capture framerate" => "限制采集帧率",
        "Use anti-cheat compatibility hook" => "使用反作弊兼容性钩子",
        "Capture third-party overlays (such as steam)" => "采集第三方叠加层（如 Steam）",
        "Force SDR" => "强制 SDR",
        "Capture Audio (BETA)" => "采集音频（测试版）",
        "Hook Rate" => "挂钩速率",
        "Capture Method" => "采集方式",
        "BitBlt (Windows 7 and up)" => "BitBlt（Windows 7 及更高版本）",
        "Windows 10 (1903 and up)" => "Windows 10（1903 及更高版本）",
        "DXGI Desktop Duplication" => "DXGI 桌面复制",
        "Client Area" => "仅客户区",
        "Display" => "显示器",
        "Device" => "设备",
        "Use Device Timestamps" => "使用设备时间戳",
        "Default Camera" => "默认摄像机",
        "Resolution/FPS Type" => "分辨率/帧率类型",
        "Device Default" => "设备默认",
        "Resolution" => "分辨率",
        "Match Output FPS" => "匹配输出帧率",
        "Video Format" => "视频格式",
        "Color Space" => "色彩空间",
        "Color Range" => "色彩范围",
        "Buffering" => "缓冲",
        "Flip Vertically" => "垂直翻转",
        "Audio Output Mode" => "音频输出模式",
        "Capture audio only" => "仅采集音频",
        "Output desktop audio (DirectSound)" => "输出桌面音频 (DirectSound)",
        "Output desktop audio (WaveOut)" => "输出桌面音频 (WaveOut)",
        "Local file" => "本地文件",
        "Local File" => "本地文件",
        "URL" => "网址 (URL)",
        "Use custom frame rate" => "使用自定义帧率",
        "Control audio via OBS" => "通过 ROBS 控制音频",
        "Custom CSS" => "自定义 CSS",
        "Shutdown source when not visible" => "不可见时关闭来源",
        "Refresh browser when scene becomes active" => "场景激活时刷新浏览器",
        "Page permissions" => "页面权限",
        "No access to OBS" => "无 OBS 访问权限",
        "Read access to OBS status information" => "读取 OBS 状态信息权限",
        "Read access to user information" => "读取用户信息权限",
        "Basic access to OBS" => "基本 OBS 访问权限",
        "Advanced access to OBS" => "高级 OBS 访问权限",
        "Full access to OBS" => "完全 OBS 访问权限",
        "Input" => "输入源",
        "Input Format" => "输入格式",
        "Network Buffering" => "网络缓冲",
        "Reconnect Delay" => "重连延迟",
        "Use hardware decoding when available" => "可用时使用硬件解码",
        "Show nothing when playback ends" => "播放结束时不显示任何内容",
        "Apply alpha in linear space" => "在线性空间中应用透明通道",
        "YUV Color Range" => "YUV 色彩范围",

        // Built-in robs-sources properties & tooltips
        "Color" => "颜色",
        "Solid fill color with alpha transparency (packed 0xAABBGGRR)." => "带透明度的纯色填充（0xAABBGGRR 格式）。",
        "Width of the generated color frame in pixels." => "生成的色源画面宽度（像素）。",
        "Height of the generated color frame in pixels." => "生成的色源画面高度（像素）。",
        "Image File" => "图像文件",
        "Path to the image file to display (PNG, JPEG, BMP, TGA, WebP, or GIF)." => "要显示的图像文件路径（支持 PNG、JPEG、BMP、TGA、WebP、GIF）。",
        "Unload image when not showing" => "不显示时卸载图像",
        "Free decoded image memory while this source is hidden and reload it when shown." => "隐藏此来源时释放已解码的图像内存，显示时重新加载。",
        "Premultiply RGB channels with alpha in linear light space instead of sRGB." => "在线性光空间而非 sRGB 中对 RGB 通道进行预乘 Alpha 处理。",
        "Slide Mode" => "幻灯片模式",
        "Choose whether slides advance automatically or only on manual commands." => "选择幻灯片自动切换或仅通过手动指令切换。",
        "Manual (Use hotkeys to control slideshow)" => "手动（使用热键控制幻灯片）",
        "Visual transition effect used when changing slides." => "切换幻灯片时使用的转场视觉效果。",
        "Time Between Slides (milliseconds)" => "幻灯片间隔时间（毫秒）",
        "How long each slide stays visible in automatic mode." => "自动模式下每张幻灯片的停留时间。",
        "Transition Speed (milliseconds)" => "转场速度（毫秒）",
        "Duration of the fade transition between slides." => "幻灯片淡出转场的持续时间。",
        "Playback Mode" => "播放模式",
        "Controls slide ordering and whether playback repeats at the end." => "控制幻灯片播放顺序及结束后是否循环。",
        "Loop" => "循环",
        "Play Once" => "仅播放一次",
        "Random" => "随机",
        "Hide when slideshow is done" => "幻灯片结束时隐藏",
        "Fade or hide to transparent after the final slide in Play Once mode." => "“仅播放一次”模式下在最后一张幻灯片后淡出隐藏。",
        "Ordered list of image files or directories (scanned non-recursively) to display." => "按顺序显示的图像文件或文件夹列表（非递归扫描）。",
        "Font" => "字体",
        "Read from file" => "从文件读取",
        "Text File (UTF-8)" => "文本文件 (UTF-8)",
        "Text Transform" => "文本大小写转换",
        "Uppercase" => "全部大写",
        "Lowercase" => "全部小写",
        "Start Case" => "首字母大写",
        "Opacity" => "不透明度",
        "Gradient" => "渐变",
        "Gradient Color" => "渐变颜色",
        "Gradient Opacity" => "渐变不透明度",
        "Gradient Direction" => "渐变方向",
        "Background Color" => "背景颜色",
        "Background Opacity" => "背景不透明度",
        "Alignment" => "对齐方式",
        "Vertical Alignment" => "垂直对齐",
        "Outline" => "描边",
        "Outline Size" => "描边大小",
        "Outline Color" => "描边颜色",
        "Outline Opacity" => "描边不透明度",
        "Drop Shadow" => "阴影",
        "Use Chatlog Mode" => "使用聊天记录模式",
        "Chatlog Line Limit" => "聊天记录行数上限",
        "Use Custom Text Extents" => "使用自定义文本区域",
        "Wrap" => "自动换行",
        "Width of the SMPTE test pattern frame in pixels." => "SMPTE 测试图画面的宽度（像素）。",
        "Height of the SMPTE test pattern frame in pixels." => "SMPTE 测试图画面的高度（像素）。",
        "Animate" => "动态动画",
        "Draws a moving sweep line and bouncing indicator box over the bars." => "在彩条上绘制移动扫描线与弹跳指示方块。",
        "Enable Test Tone" => "启用测试音",
        "Generates a phase-continuous 48 kHz stereo sine reference tone." => "生成相位连续的 48 kHz 立体声正弦参考音。",
        "Tone Frequency" => "测试音频率",
        "Frequency of the synthesized reference sine wave." => "合成参考正弦波的频率。",
        "Tone Volume" => "测试音音量",
        "Linear amplitude of the synthesized reference sine wave." => "合成参考正弦波的线性振幅。",
        "Path to a local audio or video media file." => "本地音频或视频媒体文件的路径。",
        "Automatically restart playback from the beginning upon reaching the end." => "播放到结尾时自动从头重新播放。",
        "Speed" => "播放速度",
        "Playback speed as a percentage of real-time (1%–200%)." => "以正常播放速度百分比表示的播放速率 (1%–200%)。",
        "Restart playback when source becomes active" => "来源激活时重新开始播放",
        "Rewind and start playback whenever this source becomes visible." => "当此来源变为可见时倒回开头并开始播放。",
        "Close file when inactive" => "非活动时关闭文件",
        "Stop playback and release frame buffers while this source is hidden." => "隐藏此来源时停止播放并释放帧缓冲。",

        // =====================================================================
        // Filters Dialog (dialogs/filters.rs)
        // =====================================================================
        "Audio Filters" => "音频滤镜",
        "Effect Filters" => "效果滤镜",
        "No filters added" => "未添加滤镜",
        "This source does not advertise audio or video filter capabilities." => "此来源不支持音频或视频滤镜。",
        "Hide filter" => "隐藏滤镜",
        "Show filter" => "显示滤镜",
        "Add filter" => "添加滤镜",
        "Remove selected filter" => "移除选中的滤镜",
        "Move filter up" => "上移滤镜",
        "Move filter down" => "下移滤镜",
        "Add or select a filter on the left to adjust its parameters." => "在左侧添加或选择一个滤镜以调整其参数。",

        // Filter names
        "Gain" => "增益",
        "Compressor" => "压缩器",
        "Limiter" => "限制器",
        "Noise Gate" => "噪声门",
        "Expander" => "扩展器",
        "Upward Compressor" => "向上压缩器",
        "3-Band Equalizer" => "3 段均衡器",
        "Noise Suppression" => "噪声抑制",
        "Invert Polarity" => "反转极性",
        "Chroma Key" => "色度键",
        "Color Key" => "色值",
        "Luma Key" => "亮度键",
        "Color Correction" => "色彩校正",
        "Apply LUT" => "应用 LUT",
        "Crop/Pad" => "裁剪/填充",
        "Sharpen" => "锐化",
        "Scroll" => "滚动",
        "Image Mask/Blend" => "图像蒙版/混合",
        "HDR Tone Mapping" => "HDR 色调映射",

        // Filter parameter labels & options
        "Inverts audio waveform polarity by 180 degrees (multiplies samples by -1.0). No parameters required." => "将音频波形极性反转 180 度（采样值乘以 -1.0），无需额外参数。",
        "Ratio (X:1)" => "比率 (X:1)",
        "Ratio" => "比率",
        "Threshold" => "阈值",
        "Attack" => "起音时间",
        "Release" => "释放时间",
        "Output Gain" => "输出增益",
        "Close Threshold" => "关闭阈值",
        "Open Threshold" => "开启阈值",
        "Attack Time" => "起音时间",
        "Hold Time" => "保持时间",
        "Release Time" => "释放时间",
        "Detection:" => "检测方式：",
        "Peak" => "峰值 (Peak)",
        "Knee Width" => "拐点宽度",
        "Low (< 800 Hz)" => "低频 (< 800 Hz)",
        "Mid (800 Hz - 5 kHz)" => "中频 (800 Hz - 5 kHz)",
        "High (> 5 kHz)" => "高频 (> 5 kHz)",
        "Suppression Level" => "抑制强度",
        "Noise Floor Adaptation" => "底噪自适应",
        "Key Color Type:" => "关键颜色类型：",
        "Green" => "绿色",
        "Blue" => "蓝色",
        "Magenta" => "洋红色",
        "Custom Color" => "自定义颜色",
        "Key Color" => "关键颜色",
        "Similarity" => "相似度",
        "Smoothness" => "平滑度",
        "Key Color Spill Reduction" => "关键色溢出抑制",
        "Contrast" => "对比度",
        "Brightness" => "亮度",
        "Gamma" => "伽马值",
        "Luma Max" => "最大亮度",
        "Luma Max Smooth" => "最大亮度平滑",
        "Luma Min" => "最小亮度",
        "Luma Min Smooth" => "最小亮度平滑",
        "Saturation" => "饱和度",
        "Hue Shift" => "色相偏移",
        "Color Multiply" => "颜色正片叠底",
        "Color Add" => "颜色叠加",
        "LUT File (.cube / .png)" => "LUT 文件 (.cube / .png)",
        "Amount" => "强度",
        "Sharpness" => "锐度",
        "Horizontal Speed" => "水平滚动速度",
        "Vertical Speed" => "垂直滚动速度",
        "Alpha Mask (Color Channel)" => "Alpha 蒙版（颜色通道）",
        "Alpha Mask (Alpha Channel)" => "Alpha 蒙版（Alpha 通道）",
        "Blend (Multiply)" => "混合（正片叠底）",
        "Blend (Addition)" => "混合（相加）",
        "Blend (Subtraction)" => "混合（相减）",
        "Tone Mapping Method:" => "色调映射算法：",
        "SDR White Level" => "SDR 白电平",
        "HDR Input Maximum" => "HDR 输入最大值",
        "SDR Output Maximum" => "SDR 输出最大值",

        // =====================================================================
        // Advanced Audio Properties (dialogs/adv_audio.rs)
        // =====================================================================
        "Active Sources Only" => "仅显示活动来源",
        "Volume in % (instead of dB)" => "以百分比 (%) 显示音量（而非 dB）",
        "No active audio sources in the current scene." => "当前场景中没有活动的音频来源。",
        "No audio-capable sources in this scene collection." => "当前场景集合中没有支持音频的来源。",
        "Name" => "名称",
        "Volume (%)" => "音量 (%)",
        "Volume (dB)" => "音量 (dB)",
        "Balance" => "声道平衡",
        "Sync Offset" => "同步偏移",
        "Tracks" => "音轨",
        "(Muted)" => "（已静音）",

        // =====================================================================
        // Edit Transform Dialog (dialogs/transform.rs)
        // =====================================================================
        "Scene Item Transform" => "编辑变换",
        "Select a scene item in the canvas or Sources dock to edit its transform." => "请在预览画布或来源停靠窗口中选择一个场景项以编辑变换。",
        "(Locked)" => "（已锁定）",
        "Position, Rotation & Scale" => "位置、旋转与缩放",
        "Position:" => "位置：",
        "Scale:" => "缩放：",
        "Rotation:" => "旋转：",
        "Flip H" => "水平翻转",
        "Flip V" => "垂直翻转",
        "Top Left" => "左上",
        "Top Center" => "顶部居中",
        "Top Right" => "右上",
        "Center Left" => "左侧居中",
        "Center Right" => "右侧居中",
        "Bottom Left" => "左下",
        "Bottom Center" => "底部居中",
        "Bottom Right" => "右下",
        "Bounding Box" => "边界框",
        "No bounds" => "无边界",
        "Stretch to bounds" => "拉伸至边界",
        "Scale to inner bounds" => "缩放至内边界",
        "Scale to outer bounds" => "缩放至外边界",
        "Scale to width of bounds" => "缩放至边界宽度",
        "Scale to height of bounds" => "缩放至边界高度",
        "Maximum size only" => "仅限制最大尺寸",
        "Crop to Bounding Box" => "裁剪到边界框",
        "Bounds Align" => "边界对齐",
        "Crop" => "裁剪",

        // =====================================================================
        // OBS Importer, Add Source Modal, About Dialog (dialogs/obs_import.rs)
        // =====================================================================
        "Import Legacy OBS Studio Settings" => "导入旧版 OBS Studio 设置",
        "Migrate OBS Settings to ROBS (Non-Destructive)" => "无损迁移 OBS 设置到 ROBS",
        "Imports your existing OBS Studio global settings, profiles, and scene collections into ROBS. Your original OBS Studio folder is strictly read-only and will never be modified." => "将您现有的 OBS Studio 全局设置、配置文件和场景集合导入到 ROBS 中。原 OBS Studio 配置目录严格只读，绝不会被修改。",
        "OBS Studio Configuration Folder" => "OBS Studio 配置文件夹",
        "Path to obs-studio config folder..." => "obs-studio 配置文件夹路径...",
        "No standard legacy OBS Studio installation was found on this system. Use Browse... to pick a folder manually." => "未在系统中检测到标准位置的旧版 OBS Studio 安装目录，请点击“浏览...”手动选择。",
        "Also import stream keys & WebSocket credentials (off by default for security)" => "同时导入推流码与 WebSocket 凭证（出于安全默认关闭）",
        "Discovered Legacy OBS Content" => "检测到的旧版 OBS 内容",
        "Config Files:" => "配置文件：",
        "  None found" => "  未找到",
        "No legacy OBS Studio installation detected automatically. Click Browse... to choose an obs-studio configuration directory." => "未能自动检测到旧版 OBS Studio 配置目录，请点击“浏览...”手动选择 obs-studio 文件夹。",
        "Migration Complete" => "迁移完成",
        "Migrated" => "已迁移",
        "Skipped / Unchanged" => "已跳过 / 未更改",
        "none" => "无",
        "Create new:" => "新建：",
        "Enter source name..." => "输入来源名称...",
        "Source name cannot be empty." => "来源名称不能为空。",
        "A source with this name already exists." => "已存在同名的来源。",
        "ROBS - Rust Open Broadcaster Studio" => "ROBS - Rust 开源推流录屏工作室",
        "Clean-room, memory-safe rewrite of OBS Studio written entirely in Rust with zero libobs C linkage." => "完全使用 Rust 从零重写的内存安全版 OBS Studio，零 libobs C 依赖。",
        "  - Pure-Rust core engine, atomic TOML/JSON persistence, and undo/redo history" => "  - 纯 Rust 核心引擎、原子化 TOML/JSON 存储与撤销/重做历史",
        "  - Hardware-accelerated wgpu compositor with 10 GPU filters and 6 transitions" => "  - 硬件加速 wgpu 合成器，内置 10 种 GPU 滤镜与 6 种转场特效",
        "  - 6-track 32-bit float audio mixer with 9 real-time DSP filters and peak meters" => "  - 6 轨 32 位浮点混音器，配备 9 种实时 DSP 滤镜与峰值表",
        "  - Crash-resilient Hybrid MP4 recording, GOP replay buffer, and RTMP streaming" => "  - 防崩溃混合 MP4 录制、GOP 回放缓存与 RTMP 推流",
        "  - Built-in OBS WebSocket v5 server and non-destructive OBS Studio migrator" => "  - 内置 OBS WebSocket v5 服务器与无损旧版 OBS 迁移器",
        "License: GPL-2.0-or-later" => "开源协议：GPL-2.0-or-later",
        "GitHub Repository" => "GitHub 代码仓库",

        // =====================================================================
        // Tools Dialogs (dialogs/tools.rs & robs-media clip compressor)
        // =====================================================================
        "Enter name..." => "输入名称...",
        "Name cannot be empty." => "名称不能为空。",

        // Remux Recordings
        "Remux Recordings" => "录像转封装",
        "Remux" => "转封装",
        "Remux recorded FLV, MKV, MOV, or fragmented MP4 files into a standard MP4 container without re-encoding." => "将录制的 FLV、MKV、MOV 或分段 MP4 文件无损重新封装为标准 MP4 容器（无需重新编码）。",
        "OBS Recording:" => "录像源文件：",
        "Select source recording file..." => "选择源录像文件...",
        "Recordings" => "录像文件",
        "Target File:" => "目标文件：",
        "Output .mp4 path..." => "输出 .mp4 路径...",
        "MP4 Video" => "MP4 视频",

        // Clip Compressor
        "Compress Clip to Target Size" => "按目标大小压缩视频片段",
        "Cancel Compression" => "取消压缩",
        "Shrink any recorded clip to fit strictly under a target file size (for example 10 MB or 20 MB for Discord) using GPU-accelerated H.264/AAC encoding." => "使用 GPU 加速 H.264/AAC 编码将任意录像片段精准压缩至目标体积以内（例如用于聊天分享的 10 MB 或 20 MB）。",
        "Source Clip:" => "源视频片段：",
        "Select a recorded video clip..." => "选择要压缩的视频片段...",
        "Video Clips" => "视频片段",
        "Latest Clip" => "最新录像",
        "Select the most recent video in your recordings folder" => "选择录像文件夹中最新的视频文件",
        "No video clips found in recordings folder" => "录像文件夹中未找到视频片段",
        "Output MP4:" => "输出 MP4：",
        "Compressed output .mp4 path..." => "压缩后的 .mp4 输出路径...",
        "Target Size & Quality" => "目标大小与画质",
        "10 MB (Discord)" => "10 MB (Discord)",
        "Max Output Size:" => "最大输出大小：",
        "Resolution Cap:" => "分辨率上限：",
        "Frame Rate Cap:" => "帧率上限：",
        "Auto (Recommended)" => "自动（推荐）",
        "Keep Original" => "保持原始",
        "Max 1080p" => "最高 1080p",
        "Max 720p" => "最高 720p",
        "Max 480p" => "最高 480p",
        "Max 60 fps" => "最高 60 fps",
        "Max 30 fps" => "最高 30 fps",
        "Force re-encode even if the clip is already under the target size" => "即使视频已小于目标大小也强制重新编码",
        "No audio" => "无音频",
        "Open Folder" => "打开文件夹",
        "Copy Output Path" => "复制输出路径",
        "Compressed clip path copied to clipboard" => "已复制压缩视频路径到剪贴板",
        "Probing clip..." => "正在分析视频片段...",
        "Cancelling..." => "正在取消...",
        "Already under target size - copying..." => "已低于目标大小，正在直接复制...",

        // Output Timer
        "Output Timer" => "输出计时器",
        "Streaming & Recording timers active" => "推流与录制计时器运行中",
        "Streaming timer active" => "推流计时器运行中",
        "Recording timer active" => "录制计时器运行中",
        "No active timers" => "无活动计时器",
        "Streaming Timer" => "推流计时器",
        "Stop streaming after:" => "在此时间后停止推流：",
        "Streaming output timer stopped" => "推流输出计时器已停止",
        "Streaming output timer started" => "推流输出计时器已启动",
        "Enable streaming timer every time" => "每次推流时自动启用计时器",
        "Streaming timer: 00:00:00" => "推流计时器：00:00:00",
        "Recording Timer" => "录制计时器",
        "Stop recording after:" => "在此时间后停止录制：",
        "Recording output timer stopped" => "录制输出计时器已停止",
        "Recording output timer started" => "录制输出计时器已启动",
        "Enable recording timer every time" => "每次录制时自动启用计时器",
        "Pause timer when recording is paused" => "暂停录制时同时暂停计时器",
        "Recording timer: 00:00:00" => "录制计时器：00:00:00",

        // Auto-Configuration Wizard
        "Auto-Configuration Wizard" => "自动配置向导",
        "Apply Settings" => "应用设置",
        "Usage Information" => "使用场景",
        "Specify what you want to use ROBS Studio for. You can always adjust individual settings later in Settings." => "请选择您使用 ROBS Studio 的主要目的。您随时可以在“设置”中单独调整各项参数。",
        "Optimize for streaming, recording is secondary" => "优先优化推流直播，录制为辅",
        "Optimize just for recording, I will not be streaming" => "仅优化本地录制，不进行推流",
        "I will only be using the virtual camera" => "仅使用虚拟摄像机",
        "Video Settings" => "视频设置",
        "Choose your base canvas resolution, target frame rate, and preferred encoder profile." => "选择基础画布分辨率、目标帧率以及偏好的编码器配置。",
        "1920x1080 (Full HD)" => "1920x1080（全高清）",
        "2560x1440 (QHD)" => "2560x1440 (2K QHD)",
        "3840x2160 (4K UHD)" => "3840x2160 (4K 超高清)",
        "1280x720 (HD)" => "1280x720（高清）",
        "Either 60 or 30, prefer 60" => "60 或 30，优先 60",
        "Target Bitrate (kbps):" => "目标码率 (kbps)：",
        "Encoder Preference:" => "编码器偏好：",
        "Prefer hardware encoding (NVENC / GPU)" => "优先使用硬件编码 (NVENC / GPU)",
        "Final Results" => "推荐配置结果",
        "ROBS Studio has calculated the following recommended profile settings. Click Apply Settings to save them." => "ROBS Studio 已为您计算出以下推荐配置，点击“应用设置”即可保存生效。",

        // Automatic Scene Switcher
        "Automatic Scene Switcher" => "自动场景切换器",
        "Automatic Scene Switcher started" => "自动场景切换器已启动",
        "Automatic Scene Switcher stopped" => "自动场景切换器已停止",
        "Active Window Match:" => "当前匹配窗口：",
        "(waiting for active window)" => "（等待检测活动窗口）",
        "Add Window Match Rule" => "添加窗口匹配规则",
        "Window title substring..." => "窗口标题关键词...",
        "Pick Window" => "选择窗口",
        "No windows detected" => "未检测到窗口",
        "(Scene)" => "（场景）",
        "No rules configured. Add a window title pattern and target scene above." => "尚未配置规则。请在上方输入窗口标题关键词并选择目标场景。",
        "Window Title Pattern" => "窗口标题匹配规则",
        "Target Scene" => "目标场景",
        "Remove rule" => "移除规则",
        "When no window matches:" => "无窗口匹配时：",
        "Do not switch" => "不切换",
        "Check active window every:" => "活动窗口检测间隔：",

        // Missing Files
        "Missing Files" => "缺失文件",
        "Rescan" => "重新扫描",
        "All referenced media, image, slideshow, and text files exist on disk." => "所有引用的媒体、图像、幻灯片和文本文件均完好存在。",
        "The following source files could not be found. Click Browse... on any row to relink the file." => "未找到以下来源文件。点击任意行的“浏览...”可重新定位文件。",
        "Missing File Path" => "缺失文件路径",

        // Multiview
        "Multiview (Windowed)" => "多视图（窗口）",
        "Studio Mode: Click to load Preview, double-click to transition to Program" => "工作室模式：单击加载至预览，双击转场至输出",
        "Click any scene tile to switch live Program scene" => "点击任意场景卡片以切换当前输出场景",
        "No GPU Preview Texture" => "无 GPU 预览纹理",
        "LIVE" => "输出",
        "PVW" => "预览",

        // Log Viewer
        "Current Log File" => "当前日志文件",
        "Copy to Clipboard" => "复制到剪贴板",
        "Open Config Folder" => "打开配置文件夹",
        "Diagnostic log copied to clipboard" => "诊断日志已复制到剪贴板",

        // Fallback: return English verbatim
        _ => en,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_language_and_preview_override_roundtrip() {
        let ctx = egui::Context::default();
        assert_eq!(active_language(&ctx), UiLanguage::EnUs);
        assert!(preview_language_override(&ctx).is_none());

        set_active_language(&ctx, UiLanguage::ZhCn);
        assert_eq!(active_language(&ctx), UiLanguage::ZhCn);
        assert_eq!(t(&ctx, "Settings"), "设置");

        set_preview_language_override(&ctx, Some(UiLanguage::EnUs));
        assert_eq!(preview_language_override(&ctx), Some(UiLanguage::EnUs));
        set_preview_language_override(&ctx, None);
        assert!(preview_language_override(&ctx).is_none());
    }

    #[test]
    fn tr_covers_core_ui_and_falls_back_cleanly() {
        assert_eq!(tr(UiLanguage::EnUs, "Start Streaming"), "Start Streaming");
        assert_eq!(tr(UiLanguage::ZhCn, "Start Streaming"), "开始推流");
        assert_eq!(tr(UiLanguage::ZhCn, "Scenes"), "场景");
        assert_eq!(tr(UiLanguage::ZhCn, "Sources"), "来源");
        assert_eq!(tr(UiLanguage::ZhCn, "Audio Mixer"), "混音器");
        assert_eq!(tr(UiLanguage::ZhCn, "Chroma Key"), "色度键");
        assert_eq!(tr(UiLanguage::ZhCn, "Display Capture"), "显示器采集");
        assert_eq!(tr(UiLanguage::ZhCn, "Unmapped Custom Label"), "Unmapped Custom Label");
    }

    #[test]
    fn dynamic_hotkey_and_target_helpers_translate_zh() {
        assert_eq!(
            tr_hotkey_label(UiLanguage::ZhCn, "Switch to scene: Gaming"),
            "切换至场景：Gaming"
        );
        assert_eq!(
            tr_hotkey_label(UiLanguage::ZhCn, "Transition: Fade"),
            "转场：Fade"
        );
        assert_eq!(
            tr_hotkey_label(UiLanguage::ZhCn, "Mic/Aux: Toggle Mute"),
            "Mic/Aux：切换静音"
        );
        assert_eq!(
            tr_hotkey_label(UiLanguage::EnUs, "Mic/Aux: Toggle Mute"),
            "Mic/Aux: Toggle Mute"
        );
        assert_eq!(
            tr_target_label(UiLanguage::ZhCn, "[Saved] Discord.exe"),
            "[已保存] Discord.exe"
        );
        assert_eq!(
            tr_target_label(UiLanguage::ZhCn, "[Saved Device] Speakers"),
            "[已保存设备] Speakers"
        );
        assert_eq!(
            tr_target_label(UiLanguage::ZhCn, "Default"),
            "默认"
        );
    }
}
