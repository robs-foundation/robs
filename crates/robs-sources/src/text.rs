//! Pure-Rust text source with system font rasterization and built-in bitmap fallback.
//!
//! [`TextSource`] provides feature parity with OBS's Text (GDI+ / FreeType 2) sources
//! without any C or platform-toolkit dependencies:
//!
//! - System font discovery via `fontdb` (lazily initialized once per process) and
//!   anti-aliased outline rasterization via `ab_glyph`.
//! - Automatic fallback to an embedded scalable 5×7 ASCII bitmap font whenever no
//!   system font is available (for example, in headless CI containers).
//! - Word wrapping inside custom text extents, chatlog last-N-lines truncation,
//!   case transforms, horizontal/vertical alignment, linear color gradients at arbitrary
//!   angles, background box fills, circular outline dilation, drop shadow (`+4, +4`),
//!   underline/strikeout decorations, and automatic 1-second file hot-reloading.
//!
//! All packed `u32` color settings use `0xRRGGBBAA` byte order (for example,
//! `0xFFFF_FFFF` for opaque white and `0x0000_00FF` for opaque black). Rendered video
//! frames are premultiplied RGBA8 (`r <= a`, `g <= a`, `b <= a`).

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use ab_glyph::{Font, FontRef, GlyphId, PxScale, ScaleFont, point};
use robs_core::properties::{
    ListOption, ListStyle, PathStyle, PropertySchema, TextStyle,
};
use robs_core::settings::{FontDesc, Settings};
use robs_core::types::SourceCaps;
use serde_json::json;

use crate::traits::{SourceRuntime, VideoFrameRgba};

/// Default packed RGBA color for foreground text (opaque white, `0xRRGGBBAA`).
pub const DEFAULT_TEXT_COLOR: u32 = 0xFFFF_FFFF;

/// Default packed RGBA color for outlines and backgrounds (opaque black, `0xRRGGBBAA`).
pub const DEFAULT_BLACK_COLOR: u32 = 0x0000_00FF;

/// Interval in seconds between file modification checks when `read_from_file` is enabled.
const FILE_POLL_INTERVAL_SEC: f32 = 1.0;

/// Horizontal and vertical pixel offset applied to the drop shadow layer.
const DROP_SHADOW_OFFSET: i32 = 4;

/// Maximum canvas dimension in pixels supported for rendered text frames.
const MAX_EXTENT_DIM: u32 = 4096;

/// Minimum custom extent dimension in pixels.
const MIN_EXTENT_DIM: u32 = 32;

/// Global lazily-loaded system font database shared across all [`TextSource`] instances.
static SYSTEM_FONTS: OnceLock<fontdb::Database> = OnceLock::new();

/// Global lazily-loaded CJK fallback system font used when the primary font lacks a glyph.
static CJK_FALLBACK_FONT: OnceLock<Option<(Arc<[u8]>, u32)>> = OnceLock::new();

fn system_fonts() -> &'static fontdb::Database {
    SYSTEM_FONTS.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        db
    })
}

/// Resolves and caches a system CJK font capable of rendering Simplified Chinese glyphs.
fn cjk_fallback_font_bytes() -> Option<(Arc<[u8]>, u32)> {
    CJK_FALLBACK_FONT
        .get_or_init(|| {
            let db = system_fonts();
            const CANDIDATES: &[&str] = &[
                "Microsoft YaHei",
                "Microsoft YaHei UI",
                "PingFang SC",
                "Hiragino Sans GB",
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "Source Han Sans SC",
                "WenQuanYi Micro Hei",
                "WenQuanYi Zen Hei",
                "DengXian",
                "SimHei",
                "SimSun",
            ];
            for name in CANDIDATES {
                let query = fontdb::Query {
                    families: &[fontdb::Family::Name(name)],
                    ..fontdb::Query::default()
                };
                if let Some(id) = db.query(&query) {
                    let loaded = db
                        .with_face_data(id, |bytes, index| {
                            let parsed = FontRef::try_from_slice_and_index(bytes, index).ok()?;
                            if parsed.glyph_id('中') == GlyphId(0) {
                                return None;
                            }
                            Some((Arc::<[u8]>::from(bytes), index))
                        })
                        .flatten();
                    if loaded.is_some() {
                        return loaded;
                    }
                }
            }
            None
        })
        .clone()
}

/// Case transformation applied to text content before layout and rasterization.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TextTransform {
    /// Leave text casing unchanged.
    #[default]
    None,
    /// Convert all characters to uppercase.
    Uppercase,
    /// Convert all characters to lowercase.
    Lowercase,
    /// Capitalize the first character of every whitespace-delimited word and lowercase the rest.
    Startcase,
}

impl TextTransform {
    /// Decodes a [`TextTransform`] from its numeric setting representation (`0..=3`).
    #[must_use]
    pub const fn from_i64(value: i64) -> Self {
        match value {
            1 => Self::Uppercase,
            2 => Self::Lowercase,
            3 => Self::Startcase,
            _ => Self::None,
        }
    }

    /// Encodes this [`TextTransform`] into its numeric setting representation (`0..=3`).
    #[must_use]
    pub const fn as_i64(self) -> i64 {
        match self {
            Self::None => 0,
            Self::Uppercase => 1,
            Self::Lowercase => 2,
            Self::Startcase => 3,
        }
    }

    /// Applies this case transformation to `input`, returning the transformed string.
    #[must_use]
    pub fn apply(self, input: &str) -> String {
        match self {
            Self::None => input.to_owned(),
            Self::Uppercase => input.to_uppercase(),
            Self::Lowercase => input.to_lowercase(),
            Self::Startcase => {
                let mut out = String::with_capacity(input.len());
                let mut at_word_start = true;
                for ch in input.chars() {
                    if ch.is_whitespace() {
                        out.push(ch);
                        at_word_start = true;
                    } else if at_word_start {
                        for upper in ch.to_uppercase() {
                            out.push(upper);
                        }
                        at_word_start = false;
                    } else {
                        for lower in ch.to_lowercase() {
                            out.push(lower);
                        }
                    }
                }
                out
            }
        }
    }
}

/// Horizontal text alignment within the rendered bounding box or custom extents.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TextHAlign {
    /// Align each line to the left edge.
    #[default]
    Left,
    /// Center each line horizontally.
    Center,
    /// Align each line to the right edge.
    Right,
}

impl TextHAlign {
    /// Parses a [`TextHAlign`] from a setting string (`"left"`, `"center"`, `"right"`).
    #[must_use]
    pub fn from_setting(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "center" => Self::Center,
            "right" => Self::Right,
            _ => Self::Left,
        }
    }

    /// Returns the canonical setting string for this horizontal alignment.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
}

/// Vertical text alignment within custom text extents.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TextVAlign {
    /// Align the text block to the top edge.
    #[default]
    Top,
    /// Center the text block vertically.
    Center,
    /// Align the text block to the bottom edge.
    Bottom,
}

impl TextVAlign {
    /// Parses a [`TextVAlign`] from a setting string (`"top"`, `"center"`, `"bottom"`).
    #[must_use]
    pub fn from_setting(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "center" => Self::Center,
            "bottom" => Self::Bottom,
            _ => Self::Top,
        }
    }

    /// Returns the canonical setting string for this vertical alignment.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Center => "center",
            Self::Bottom => "bottom",
        }
    }
}

/// Cached resolved font data loaded from the system font database.
#[derive(Clone, Debug)]
struct CachedSystemFont {
    face: String,
    style: String,
    bold: bool,
    italic: bool,
    data: Option<(Arc<[u8]>, u32)>,
}

/// Snapshot of visual configuration parameters parsed from [`Settings`].
#[derive(Clone, Debug)]
struct TextConfig {
    font: FontDesc,
    text: String,
    read_from_file: bool,
    file: PathBuf,
    transform: TextTransform,
    color: u32,
    opacity: u32,
    gradient: bool,
    gradient_color: u32,
    gradient_opacity: u32,
    gradient_dir: f64,
    bk_color: u32,
    bk_opacity: u32,
    align: TextHAlign,
    valign: TextVAlign,
    outline: bool,
    outline_size: u32,
    outline_color: u32,
    outline_opacity: u32,
    drop_shadow: bool,
    chatlog: bool,
    chatlog_lines: usize,
    extents: bool,
    extents_cx: u32,
    extents_cy: u32,
    extents_wrap: bool,
}

impl Default for TextConfig {
    fn default() -> Self {
        Self {
            font: FontDesc::default(),
            text: String::new(),
            read_from_file: false,
            file: PathBuf::new(),
            transform: TextTransform::None,
            color: DEFAULT_TEXT_COLOR,
            opacity: 100,
            gradient: false,
            gradient_color: DEFAULT_TEXT_COLOR,
            gradient_opacity: 100,
            gradient_dir: 90.0,
            bk_color: DEFAULT_BLACK_COLOR,
            bk_opacity: 0,
            align: TextHAlign::Left,
            valign: TextVAlign::Top,
            outline: false,
            outline_size: 2,
            outline_color: DEFAULT_BLACK_COLOR,
            outline_opacity: 100,
            drop_shadow: false,
            chatlog: false,
            chatlog_lines: 6,
            extents: false,
            extents_cx: 100,
            extents_cy: 100,
            extents_wrap: true,
        }
    }
}

/// Pure-Rust text rendering source with OBS Text (GDI+ / FreeType 2) feature parity.
///
/// Renders anti-aliased glyphs into a premultiplied RGBA8 [`VideoFrameRgba`], supporting
/// system fonts via `fontdb` + `ab_glyph` with an automatic built-in 5×7 scalable bitmap
/// font fallback, plus outlines, drop shadows, linear gradients, background fills,
/// chatlog line limiting, word wrapping, and 1-second file hot-reloading.
#[derive(Clone, Debug)]
pub struct TextSource {
    config: TextConfig,
    loaded_file_text: String,
    last_file_mtime: Option<SystemTime>,
    last_file_len: Option<u64>,
    file_poll_accum_sec: f32,
    cached_font: Option<CachedSystemFont>,
    frame: Option<VideoFrameRgba>,
    generation: u64,
    force_bitmap_fallback: bool,
}

impl Default for TextSource {
    fn default() -> Self {
        Self::new()
    }
}

impl TextSource {
    /// Creates a new [`TextSource`] initialized with OBS-matching default settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: TextConfig::default(),
            loaded_file_text: String::new(),
            last_file_mtime: None,
            last_file_len: None,
            file_poll_accum_sec: 0.0,
            cached_font: None,
            frame: None,
            generation: 0,
            force_bitmap_fallback: false,
        }
    }

    /// Returns the currently active raw text (either inline text or file-loaded text).
    #[must_use]
    pub fn active_raw_text(&self) -> &str {
        if self.config.read_from_file {
            &self.loaded_file_text
        } else {
            &self.config.text
        }
    }

    /// Returns the currently active text after chatlog truncation and case transform.
    #[must_use]
    pub fn processed_text(&self) -> String {
        preprocess_text(
            self.active_raw_text(),
            self.config.chatlog,
            self.config.chatlog_lines,
            self.config.transform,
        )
    }

    /// Forces use of the embedded 5×7 bitmap font fallback (useful for deterministic tests).
    #[cfg(test)]
    fn set_force_bitmap_fallback(&mut self, force: bool) {
        self.force_bitmap_fallback = force;
        self.rerender();
    }

    /// Resolves and caches system font bytes matching `self.config.font`.
    fn resolve_system_font(&mut self) -> Option<(Arc<[u8]>, u32)> {
        if self.force_bitmap_fallback {
            return None;
        }
        let font = &self.config.font;
        if let Some(cached) = &self.cached_font
            && cached.face == font.face
            && cached.style == font.style
            && cached.bold == font.bold
            && cached.italic == font.italic
        {
            return cached.data.clone();
        }

        let data = load_system_font_bytes(font);
        self.cached_font = Some(CachedSystemFont {
            face: font.face.clone(),
            style: font.style.clone(),
            bold: font.bold,
            italic: font.italic,
            data: data.clone(),
        });
        data
    }

    /// Checks the configured file for modifications and reloads it if changed.
    ///
    /// Returns `true` when new content was loaded from disk.
    fn reload_file_if_changed(&mut self, force: bool) -> bool {
        if !self.config.read_from_file || self.config.file.as_os_str().is_empty() {
            return false;
        }
        let Ok(meta) = fs::metadata(&self.config.file) else {
            if force && !self.loaded_file_text.is_empty() {
                self.loaded_file_text.clear();
                self.last_file_mtime = None;
                self.last_file_len = None;
                return true;
            }
            return false;
        };

        let mtime = meta.modified().ok();
        let len = Some(meta.len());
        let changed = force || mtime != self.last_file_mtime || len != self.last_file_len;
        if !changed {
            return false;
        }

        let content = match fs::read_to_string(&self.config.file) {
            Ok(s) => s,
            Err(_) => match fs::read(&self.config.file) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(_) => return false,
            },
        };

        self.last_file_mtime = mtime;
        self.last_file_len = len;
        let text_changed = force || content != self.loaded_file_text;
        self.loaded_file_text = content;
        text_changed
    }

    /// Re-renders the internal premultiplied RGBA8 video frame and bumps `generation`.
    fn rerender(&mut self) {
        let font_data = self.resolve_system_font();
        let fallback_data = if self.force_bitmap_fallback {
            None
        } else {
            cjk_fallback_font_bytes()
        };
        let processed = self.processed_text();

        self.generation = self.generation.wrapping_add(1).max(1);
        let generation = self.generation;

        self.frame = render_text_frame(
            &processed,
            &self.config,
            font_data.as_ref().map(|(bytes, idx)| (bytes.as_ref(), *idx)),
            fallback_data
                .as_ref()
                .map(|(bytes, idx)| (bytes.as_ref(), *idx)),
            generation,
        );
    }
}

impl SourceRuntime for TextSource {
    fn type_id(&self) -> &'static str {
        "text_source"
    }

    fn display_name(&self) -> &'static str {
        "Text"
    }

    fn caps(&self) -> SourceCaps {
        SourceCaps::VIDEO | SourceCaps::CUSTOM_DRAW | SourceCaps::SRGB
    }

    fn property_schema(&self) -> PropertySchema {
        PropertySchema::builder()
            .font("font", "Font")
            .bool("read_from_file", "Read from file")
            .path(
                "file",
                "Text File (UTF-8)",
                PathStyle::FileOpen,
                "Text Files (*.txt);;All Files (*.*)",
                "",
            )
            .visible(self.config.read_from_file)
            .text("text", "Text", TextStyle::Multiline)
            .visible(!self.config.read_from_file)
            .list(
                "transform",
                "Text Transform",
                ListStyle::Dropdown,
                vec![
                    ListOption::new("None", json!(0)),
                    ListOption::new("Uppercase", json!(1)),
                    ListOption::new("Lowercase", json!(2)),
                    ListOption::new("Start Case", json!(3)),
                ],
            )
            .color_alpha("color", "Color")
            .int_slider("opacity", "Opacity", 0, 100, 1)
            .suffix("%")
            .bool("gradient", "Gradient")
            .color_alpha("gradient_color", "Gradient Color")
            .visible(self.config.gradient)
            .int_slider("gradient_opacity", "Gradient Opacity", 0, 100, 1)
            .suffix("%")
            .visible(self.config.gradient)
            .float_slider("gradient_dir", "Gradient Direction", 0.0, 360.0, 1.0)
            .suffix("°")
            .visible(self.config.gradient)
            .color_alpha("bk_color", "Background Color")
            .int_slider("bk_opacity", "Background Opacity", 0, 100, 1)
            .suffix("%")
            .list(
                "align",
                "Alignment",
                ListStyle::Dropdown,
                vec![
                    ListOption::new("Left", json!("left")),
                    ListOption::new("Center", json!("center")),
                    ListOption::new("Right", json!("right")),
                ],
            )
            .list(
                "valign",
                "Vertical Alignment",
                ListStyle::Dropdown,
                vec![
                    ListOption::new("Top", json!("top")),
                    ListOption::new("Center", json!("center")),
                    ListOption::new("Bottom", json!("bottom")),
                ],
            )
            .bool("outline", "Outline")
            .int_slider("outline_size", "Outline Size", 1, 20, 1)
            .suffix("px")
            .visible(self.config.outline)
            .color_alpha("outline_color", "Outline Color")
            .visible(self.config.outline)
            .int_slider("outline_opacity", "Outline Opacity", 0, 100, 1)
            .suffix("%")
            .visible(self.config.outline)
            .bool("drop_shadow", "Drop Shadow")
            .bool("chatlog", "Use Chatlog Mode")
            .int("chatlog_lines", "Chatlog Line Limit", 1, 1000, 1)
            .visible(self.config.chatlog)
            .bool("extents", "Use Custom Text Extents")
            .int(
                "extents_cx",
                "Width",
                i64::from(MIN_EXTENT_DIM),
                i64::from(MAX_EXTENT_DIM),
                1,
            )
            .suffix("px")
            .visible(self.config.extents)
            .int(
                "extents_cy",
                "Height",
                i64::from(MIN_EXTENT_DIM),
                i64::from(MAX_EXTENT_DIM),
                1,
            )
            .suffix("px")
            .visible(self.config.extents)
            .bool("extents_wrap", "Wrap")
            .visible(self.config.extents)
            .build()
    }

    fn default_settings(&self) -> Settings {
        let mut s = Settings::new();
        s.set_default_font("font", &FontDesc::default());
        s.set_default_str("text", "");
        s.set_default_bool("read_from_file", false);
        s.set_default_str("file", "");
        s.set_default_i64("transform", TextTransform::None.as_i64());
        s.set_default_color("color", DEFAULT_TEXT_COLOR);
        s.set_default_i64("opacity", 100);
        s.set_default_bool("gradient", false);
        s.set_default_color("gradient_color", DEFAULT_TEXT_COLOR);
        s.set_default_i64("gradient_opacity", 100);
        s.set_default_f64("gradient_dir", 90.0);
        s.set_default_color("bk_color", DEFAULT_BLACK_COLOR);
        s.set_default_i64("bk_opacity", 0);
        s.set_default_str("align", TextHAlign::Left.as_str());
        s.set_default_str("valign", TextVAlign::Top.as_str());
        s.set_default_bool("outline", false);
        s.set_default_i64("outline_size", 2);
        s.set_default_color("outline_color", DEFAULT_BLACK_COLOR);
        s.set_default_i64("outline_opacity", 100);
        s.set_default_bool("drop_shadow", false);
        s.set_default_bool("chatlog", false);
        s.set_default_i64("chatlog_lines", 6);
        s.set_default_bool("extents", false);
        s.set_default_i64("extents_cx", 100);
        s.set_default_i64("extents_cy", 100);
        s.set_default_bool("extents_wrap", true);
        s
    }

    fn apply_settings(&mut self, settings: &Settings) {
        let mut merged = self.default_settings();
        merged.merge_from(settings);

        let mut font = merged.get_font("font");
        if font.size == 0 {
            font.size = 48;
        }
        font.size = font.size.clamp(6, 512);

        let new_file = PathBuf::from(merged.get_str("file"));
        let file_changed = new_file != self.config.file;
        let read_from_file = merged.get_bool("read_from_file");

        self.config = TextConfig {
            font,
            text: merged.get_string("text"),
            read_from_file,
            file: new_file,
            transform: TextTransform::from_i64(merged.get_i64("transform")),
            color: merged.get_color("color"),
            opacity: merged.get_i64("opacity").clamp(0, 100) as u32,
            gradient: merged.get_bool("gradient"),
            gradient_color: merged.get_color("gradient_color"),
            gradient_opacity: merged.get_i64("gradient_opacity").clamp(0, 100) as u32,
            gradient_dir: merged.get_f64("gradient_dir"),
            bk_color: merged.get_color("bk_color"),
            bk_opacity: merged.get_i64("bk_opacity").clamp(0, 100) as u32,
            align: TextHAlign::from_setting(merged.get_str("align")),
            valign: TextVAlign::from_setting(merged.get_str("valign")),
            outline: merged.get_bool("outline"),
            outline_size: merged.get_i64("outline_size").clamp(1, 20) as u32,
            outline_color: merged.get_color("outline_color"),
            outline_opacity: merged.get_i64("outline_opacity").clamp(0, 100) as u32,
            drop_shadow: merged.get_bool("drop_shadow"),
            chatlog: merged.get_bool("chatlog"),
            chatlog_lines: merged.get_i64("chatlog_lines").clamp(1, 1000) as usize,
            extents: merged.get_bool("extents"),
            extents_cx: merged
                .get_i64("extents_cx")
                .clamp(i64::from(MIN_EXTENT_DIM), i64::from(MAX_EXTENT_DIM))
                as u32,
            extents_cy: merged
                .get_i64("extents_cy")
                .clamp(i64::from(MIN_EXTENT_DIM), i64::from(MAX_EXTENT_DIM))
                as u32,
            extents_wrap: merged.get_bool("extents_wrap"),
        };

        if file_changed {
            self.last_file_mtime = None;
            self.last_file_len = None;
            self.file_poll_accum_sec = 0.0;
        }

        if self.config.read_from_file {
            self.reload_file_if_changed(true);
        }

        self.rerender();
    }

    fn tick(&mut self, dt_sec: f32) {
        if !self.config.read_from_file || !dt_sec.is_finite() || dt_sec <= 0.0 {
            return;
        }
        self.file_poll_accum_sec += dt_sec;
        if self.file_poll_accum_sec >= FILE_POLL_INTERVAL_SEC {
            self.file_poll_accum_sec %= FILE_POLL_INTERVAL_SEC;
            if self.reload_file_if_changed(false) {
                self.rerender();
            }
        }
    }

    fn video_frame(&self) -> Option<&VideoFrameRgba> {
        self.frame.as_ref()
    }
}

/// Applies line-ending normalization, optional chatlog truncation, and case transformation.
fn preprocess_text(
    raw: &str,
    chatlog: bool,
    chatlog_lines: usize,
    transform: TextTransform,
) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let after_chatlog = if chatlog {
        let limit = chatlog_lines.clamp(1, 1000);
        let all_lines: Vec<&str> = normalized.lines().collect();
        let start = all_lines.len().saturating_sub(limit);
        all_lines[start..].join("\n")
    } else {
        normalized
    };
    transform.apply(&after_chatlog)
}

/// Queries the global system font database for the closest match to `desc`.
fn load_system_font_bytes(desc: &FontDesc) -> Option<(Arc<[u8]>, u32)> {
    let db = system_fonts();
    let style_lower = desc.style.to_ascii_lowercase();

    let weight = if desc.bold || style_lower.contains("bold") {
        fontdb::Weight::BOLD
    } else if style_lower.contains("semibold") || style_lower.contains("demibold") {
        fontdb::Weight::SEMIBOLD
    } else if style_lower.contains("medium") {
        fontdb::Weight::MEDIUM
    } else if style_lower.contains("light") {
        fontdb::Weight::LIGHT
    } else if style_lower.contains("black") || style_lower.contains("heavy") {
        fontdb::Weight::BLACK
    } else {
        fontdb::Weight::NORMAL
    };

    let style = if desc.italic || style_lower.contains("italic") {
        fontdb::Style::Italic
    } else if style_lower.contains("oblique") {
        fontdb::Style::Oblique
    } else {
        fontdb::Style::Normal
    };

    let mut families = Vec::with_capacity(4);
    if !desc.face.trim().is_empty() {
        families.push(fontdb::Family::Name(desc.face.trim()));
    }
    families.push(fontdb::Family::SansSerif);
    families.push(fontdb::Family::Serif);
    families.push(fontdb::Family::Monospace);

    let query = fontdb::Query {
        families: &families,
        weight,
        style,
        ..fontdb::Query::default()
    };

    let id = db.query(&query)?;
    db.with_face_data(id, |bytes, index| {
        FontRef::try_from_slice_and_index(bytes, index)
            .ok()
            .map(|_| (Arc::<[u8]>::from(bytes), index))
    })
    .flatten()
}

/// Font metrics needed for multi-line layout and decoration placement.
#[derive(Copy, Clone, Debug)]
struct FontMetrics {
    ascent: f32,
    line_height: f32,
}

/// Active glyph rasterization backend (vector `ab_glyph` font with optional CJK fallback,
/// or built-in 5×7 bitmap font).
enum RasterFont<'a> {
    Vector {
        font: FontRef<'a>,
        fallback: Option<FontRef<'a>>,
        scale: PxScale,
    },
    Bitmap {
        pixel_size: f32,
        bold: bool,
        italic: bool,
    },
}

impl<'a> RasterFont<'a> {
    fn metrics(&self) -> FontMetrics {
        match self {
            Self::Vector { font, scale, .. } => {
                let scaled = font.as_scaled(*scale);
                let ascent = scaled.ascent().max(1.0);
                let descent = scaled.descent().abs();
                let line_gap = scaled.line_gap().max(0.0);
                let line_height = (ascent + descent + line_gap).ceil().max(1.0);
                FontMetrics {
                    ascent,
                    line_height,
                }
            }
            Self::Bitmap { pixel_size, .. } => {
                let unit = (*pixel_size / 7.0).max(1.0);
                let ascent = (7.0 * unit).ceil();
                let line_height = (9.0 * unit).ceil().max(1.0);
                FontMetrics {
                    ascent,
                    line_height,
                }
            }
        }
    }

    fn measure_line(&self, line: &str) -> f32 {
        match self {
            Self::Vector {
                font,
                fallback,
                scale,
            } => {
                let scaled = font.as_scaled(*scale);
                let fb_scaled = fallback.as_ref().map(|f| f.as_scaled(*scale));
                let mut width = 0.0f32;
                let mut prev: Option<(bool, GlyphId)> = None;
                for ch in line.chars() {
                    let primary_gid = scaled.glyph_id(ch);
                    let use_fallback = primary_gid == GlyphId(0)
                        && !ch.is_control()
                        && !ch.is_whitespace()
                        && fb_scaled
                            .as_ref()
                            .is_some_and(|fb| fb.glyph_id(ch) != GlyphId(0));

                    if use_fallback {
                        if let Some(fb) = &fb_scaled {
                            let gid = fb.glyph_id(ch);
                            if let Some((true, p)) = prev {
                                width += fb.kern(p, gid);
                            }
                            width += fb.h_advance(gid);
                            prev = Some((true, gid));
                            continue;
                        }
                    }

                    if let Some((false, p)) = prev {
                        width += scaled.kern(p, primary_gid);
                    }
                    width += scaled.h_advance(primary_gid);
                    prev = Some((false, primary_gid));
                }
                width.max(0.0)
            }
            Self::Bitmap {
                pixel_size, bold, ..
            } => {
                let unit = (*pixel_size / 7.0).max(1.0);
                let extra = if *bold { unit * 0.5 } else { 0.0 };
                let char_adv = 6.0 * unit + extra;
                let count = line.chars().count();
                if count == 0 {
                    0.0
                } else {
                    (count as f32 * char_adv - unit).max(0.0)
                }
            }
        }
    }

    fn rasterize_line(
        &self,
        line: &str,
        start_x: f32,
        baseline_y: f32,
        width: u32,
        height: u32,
        mask: &mut [f32],
    ) {
        match self {
            Self::Vector {
                font,
                fallback,
                scale,
            } => {
                let scaled = font.as_scaled(*scale);
                let fb_scaled = fallback.as_ref().map(|f| f.as_scaled(*scale));
                let mut pen_x = start_x;
                let mut prev: Option<(bool, GlyphId)> = None;
                for ch in line.chars() {
                    let primary_gid = scaled.glyph_id(ch);
                    let use_fallback = primary_gid == GlyphId(0)
                        && !ch.is_control()
                        && !ch.is_whitespace()
                        && fb_scaled
                            .as_ref()
                            .is_some_and(|fb| fb.glyph_id(ch) != GlyphId(0));

                    let (active_font, gid) = if use_fallback {
                        if let (Some(fb_font), Some(fb)) = (fallback.as_ref(), fb_scaled.as_ref()) {
                            let fb_gid = fb.glyph_id(ch);
                            if let Some((true, p)) = prev {
                                pen_x += fb.kern(p, fb_gid);
                            }
                            (fb_font, fb_gid)
                        } else {
                            if let Some((false, p)) = prev {
                                pen_x += scaled.kern(p, primary_gid);
                            }
                            (font, primary_gid)
                        }
                    } else {
                        if let Some((false, p)) = prev {
                            pen_x += scaled.kern(p, primary_gid);
                        }
                        (font, primary_gid)
                    };

                    let glyph = gid.with_scale_and_position(*scale, point(pen_x, baseline_y));
                    if let Some(outlined) = active_font.outline_glyph(glyph) {
                        let bounds = outlined.px_bounds();
                        let origin_x = bounds.min.x.floor() as i32;
                        let origin_y = bounds.min.y.floor() as i32;
                        outlined.draw(|gx, gy, cov| {
                            let px = origin_x + gx as i32;
                            let py = origin_y + gy as i32;
                            if px >= 0
                                && py >= 0
                                && (px as u32) < width
                                && (py as u32) < height
                                && cov > 0.0
                            {
                                let idx = py as usize * width as usize + px as usize;
                                mask[idx] = (mask[idx] + cov).min(1.0);
                            }
                        });
                    }
                    if use_fallback {
                        if let Some(fb) = &fb_scaled {
                            pen_x += fb.h_advance(gid);
                            prev = Some((true, gid));
                            continue;
                        }
                    }
                    pen_x += scaled.h_advance(gid);
                    prev = Some((false, gid));
                }
            }
            Self::Bitmap {
                pixel_size,
                bold,
                italic,
            } => {
                let unit = (*pixel_size / 7.0).max(1.0);
                let extra = if *bold { unit * 0.5 } else { 0.0 };
                let char_adv = 6.0 * unit + extra;
                let top_y = baseline_y - 7.0 * unit;
                let mut pen_x = start_x;
                for ch in line.chars() {
                    let rows = bitmap_glyph_rows(ch);
                    for (row_idx, &bits) in rows.iter().enumerate() {
                        if bits == 0 {
                            continue;
                        }
                        let shear = if *italic {
                            (6.0 - row_idx as f32) * 0.18 * unit
                        } else {
                            0.0
                        };
                        let y0 = top_y + row_idx as f32 * unit;
                        let y1 = y0 + unit;
                        for col_idx in 0..5usize {
                            if (bits & (1 << (4 - col_idx))) == 0 {
                                continue;
                            }
                            let x0 = pen_x + col_idx as f32 * unit + shear;
                            let x1 = x0 + unit + extra;
                            fill_rect_aa(mask, width, height, x0, y0, x1, y1);
                        }
                    }
                    pen_x += char_adv;
                }
            }
        }
    }
}

/// Fills an axis-aligned rectangle `[x0, x1] × [y0, y1]` into `mask` with exact box coverage.
fn fill_rect_aa(
    mask: &mut [f32],
    width: u32,
    height: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
) {
    let min_x = (x0.floor() as i32).max(0);
    let max_x = (x1.ceil() as i32).min(width as i32);
    let min_y = (y0.floor() as i32).max(0);
    let max_y = (y1.ceil() as i32).min(height as i32);
    if min_x >= max_x || min_y >= max_y {
        return;
    }
    for py in min_y..max_y {
        let cy = ((py as f32 + 1.0).min(y1) - (py as f32).max(y0)).clamp(0.0, 1.0);
        if cy <= 0.0 {
            continue;
        }
        let row_offset = py as usize * width as usize;
        for px in min_x..max_x {
            let cx = ((px as f32 + 1.0).min(x1) - (px as f32).max(x0)).clamp(0.0, 1.0);
            let cov = cx * cy;
            if cov > 0.0 {
                let idx = row_offset + px as usize;
                mask[idx] = mask[idx].max(cov).min(1.0);
            }
        }
    }
}

/// Wraps `text` into visual lines according to `max_width` when word wrapping is active.
fn wrap_lines(text: &str, raster: &RasterFont<'_>, max_width: Option<f32>) -> Vec<String> {
    let Some(limit) = max_width else {
        return if text.is_empty() {
            Vec::new()
        } else {
            text.split('\n').map(str::to_owned).collect()
        };
    };

    if text.is_empty() {
        return Vec::new();
    }

    let limit = limit.max(1.0);
    let mut out = Vec::new();

    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            out.push(String::new());
            continue;
        }

        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            if current.is_empty() {
                if raster.measure_line(word) <= limit {
                    current.push_str(word);
                } else {
                    break_long_word(word, raster, limit, &mut out, &mut current);
                }
            } else {
                let candidate = format!("{current} {word}");
                if raster.measure_line(&candidate) <= limit {
                    current = candidate;
                } else {
                    out.push(std::mem::take(&mut current));
                    if raster.measure_line(word) <= limit {
                        current.push_str(word);
                    } else {
                        break_long_word(word, raster, limit, &mut out, &mut current);
                    }
                }
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }

    out
}

/// Splits a single word that exceeds `limit` across lines character-by-character.
fn break_long_word(
    word: &str,
    raster: &RasterFont<'_>,
    limit: f32,
    out: &mut Vec<String>,
    current: &mut String,
) {
    for ch in word.chars() {
        let mut next = current.clone();
        next.push(ch);
        if !current.is_empty() && raster.measure_line(&next) > limit {
            out.push(std::mem::take(current));
            current.push(ch);
        } else {
            current.push(ch);
        }
    }
}

/// Renders the processed text and configuration into a premultiplied RGBA8 [`VideoFrameRgba`].
fn render_text_frame(
    text: &str,
    config: &TextConfig,
    font_data: Option<(&[u8], u32)>,
    fallback_font_data: Option<(&[u8], u32)>,
    generation: u64,
) -> Option<VideoFrameRgba> {
    if text.is_empty() && !config.extents {
        return None;
    }

    let px_size = config.font.size.max(6) as f32;
    let fallback_ref = fallback_font_data
        .and_then(|(bytes, idx)| FontRef::try_from_slice_and_index(bytes, idx).ok());
    let primary_ref = font_data
        .and_then(|(bytes, idx)| FontRef::try_from_slice_and_index(bytes, idx).ok());
    let raster = match (primary_ref, fallback_ref) {
        (Some(font), fallback) => RasterFont::Vector {
            font,
            fallback,
            scale: PxScale::from(px_size),
        },
        (None, Some(font)) => RasterFont::Vector {
            font,
            fallback: None,
            scale: PxScale::from(px_size),
        },
        (None, None) => RasterFont::Bitmap {
            pixel_size: px_size,
            bold: config.font.bold,
            italic: config.font.italic,
        },
    };

    let outline_pad = if config.outline {
        config.outline_size.clamp(1, 20)
    } else {
        0
    };
    let shadow_pad = if config.drop_shadow {
        DROP_SHADOW_OFFSET as u32
    } else {
        0
    };
    let italic_pad = if config.font.italic {
        (config.font.size / 5).max(2)
    } else {
        0
    };

    let pad_left = outline_pad + 1;
    let pad_top = outline_pad + 1;
    let pad_right = outline_pad + shadow_pad + italic_pad + 1;
    let pad_bottom = outline_pad + shadow_pad + 1;

    let wrap_limit = if config.extents && config.extents_wrap {
        Some((config.extents_cx as f32 - (pad_left + pad_right) as f32).max(1.0))
    } else {
        None
    };

    let lines = wrap_lines(text, &raster, wrap_limit);
    let metrics = raster.metrics();
    let line_widths: Vec<f32> = lines.iter().map(|l| raster.measure_line(l)).collect();
    let max_line_w = line_widths.iter().copied().fold(0.0f32, f32::max);
    let total_text_h = (lines.len() as f32 * metrics.line_height).ceil();

    let (width, height) = if config.extents {
        (
            config.extents_cx.clamp(MIN_EXTENT_DIM, MAX_EXTENT_DIM),
            config.extents_cy.clamp(MIN_EXTENT_DIM, MAX_EXTENT_DIM),
        )
    } else {
        if lines.is_empty() {
            return None;
        }
        let w = (max_line_w.ceil() as u32 + pad_left + pad_right).clamp(1, MAX_EXTENT_DIM);
        let h = (total_text_h as u32 + pad_top + pad_bottom).clamp(1, MAX_EXTENT_DIM);
        (w, h)
    };

    let pixel_count = width as usize * height as usize;
    let mut glyph_mask = vec![0.0f32; pixel_count];

    let start_y = if config.extents {
        match config.valign {
            TextVAlign::Top => pad_top as f32,
            TextVAlign::Center => ((height as f32 - total_text_h) * 0.5).max(0.0),
            TextVAlign::Bottom => (height as f32 - pad_bottom as f32 - total_text_h).max(0.0),
        }
    } else {
        pad_top as f32
    };

    let deco_thickness = (px_size / 14.0).max(1.0).round();

    for (idx, (line, &lw)) in lines.iter().zip(line_widths.iter()).enumerate() {
        let start_x = if config.extents {
            match config.align {
                TextHAlign::Left => pad_left as f32,
                TextHAlign::Center => ((width as f32 - lw) * 0.5).max(0.0),
                TextHAlign::Right => (width as f32 - pad_right as f32 - lw).max(0.0),
            }
        } else {
            match config.align {
                TextHAlign::Left => pad_left as f32,
                TextHAlign::Center => pad_left as f32 + (max_line_w - lw) * 0.5,
                TextHAlign::Right => pad_left as f32 + (max_line_w - lw),
            }
        };

        let baseline_y = start_y + idx as f32 * metrics.line_height + metrics.ascent;
        raster.rasterize_line(line, start_x, baseline_y, width, height, &mut glyph_mask);

        if lw > 0.0 && config.font.underline {
            let uy = baseline_y + (deco_thickness * 1.25);
            fill_rect_aa(
                &mut glyph_mask,
                width,
                height,
                start_x,
                uy,
                start_x + lw,
                uy + deco_thickness,
            );
        }

        if lw > 0.0 && config.font.strikeout {
            let sy = baseline_y - metrics.ascent * 0.35;
            fill_rect_aa(
                &mut glyph_mask,
                width,
                height,
                start_x,
                sy,
                start_x + lw,
                sy + deco_thickness,
            );
        }
    }

    let outline_mask = if config.outline {
        Some(dilate_circular(
            &glyph_mask,
            width,
            height,
            config.outline_size.clamp(1, 20),
        ))
    } else {
        None
    };

    let primary_rgba = unpack_rgba(config.color, config.opacity);
    let grad_rgba = unpack_rgba(config.gradient_color, config.gradient_opacity);
    let bk_rgba = unpack_rgba(config.bk_color, config.bk_opacity);
    let outline_rgba = unpack_rgba(config.outline_color, config.outline_opacity);
    let shadow_rgba = [0.0, 0.0, 0.0, 0.5 * primary_rgba[3].max(outline_rgba[3])];

    let gradient_params = if config.gradient {
        Some(GradientParams::from_mask(
            &glyph_mask,
            width,
            height,
            config.gradient_dir,
        ))
    } else {
        None
    };

    let shadow_source: &[f32] = outline_mask.as_deref().unwrap_or(&glyph_mask);

    let mut data = vec![0u8; pixel_count * 4];
    for y in 0..height {
        let row_idx = y as usize * width as usize;
        for x in 0..width {
            let idx = row_idx + x as usize;
            let mut acc = [0.0f32; 4];

            // 1. Background box layer.
            if bk_rgba[3] > 0.0 {
                acc = blend_over_premul(acc, bk_rgba, 1.0);
            }

            // 2. Drop shadow layer (+4, +4).
            if config.drop_shadow
                && x >= DROP_SHADOW_OFFSET as u32
                && y >= DROP_SHADOW_OFFSET as u32
            {
                let sx = (x - DROP_SHADOW_OFFSET as u32) as usize;
                let sy = (y - DROP_SHADOW_OFFSET as u32) as usize;
                let scov = shadow_source[sy * width as usize + sx];
                if scov > 0.0 {
                    acc = blend_over_premul(acc, shadow_rgba, scov);
                }
            }

            // 3. Outline layer.
            if let Some(omask) = &outline_mask {
                let ocov = omask[idx];
                if ocov > 0.0 && outline_rgba[3] > 0.0 {
                    acc = blend_over_premul(acc, outline_rgba, ocov);
                }
            }

            // 4. Glyph fill layer (solid or angled linear gradient).
            let gcov = glyph_mask[idx];
            if gcov > 0.0 {
                let fill = if let Some(gp) = gradient_params {
                    let t = gp.eval(x as f32, y as f32);
                    lerp_rgba(primary_rgba, grad_rgba, t)
                } else {
                    primary_rgba
                };
                acc = blend_over_premul(acc, fill, gcov);
            }

            let out_base = idx * 4;
            let a_u8 = (acc[3].clamp(0.0, 1.0) * 255.0).round() as u8;
            data[out_base] = ((acc[0].clamp(0.0, 1.0) * 255.0).round() as u8).min(a_u8);
            data[out_base + 1] = ((acc[1].clamp(0.0, 1.0) * 255.0).round() as u8).min(a_u8);
            data[out_base + 2] = ((acc[2].clamp(0.0, 1.0) * 255.0).round() as u8).min(a_u8);
            data[out_base + 3] = a_u8;
        }
    }

    Some(VideoFrameRgba {
        width,
        height,
        data,
        generation,
    })
}

/// Precomputed projection parameters for evaluating a linear gradient across text pixels.
#[derive(Copy, Clone, Debug)]
struct GradientParams {
    dir_x: f32,
    dir_y: f32,
    min_proj: f32,
    inv_span: f32,
}

impl GradientParams {
    fn from_mask(mask: &[f32], width: u32, height: u32, angle_deg: f64) -> Self {
        let mut min_x = width;
        let mut min_y = height;
        let mut max_x = 0u32;
        let mut max_y = 0u32;
        let mut any = false;

        for y in 0..height {
            let row = y as usize * width as usize;
            for x in 0..width {
                if mask[row + x as usize] > 0.0 {
                    any = true;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                }
            }
        }

        if !any {
            min_x = 0;
            min_y = 0;
            max_x = width.saturating_sub(1);
            max_y = height.saturating_sub(1);
        }

        let rad = angle_deg.to_radians();
        let dir_x = rad.cos() as f32;
        let dir_y = rad.sin() as f32;

        let corners = [
            (min_x as f32, min_y as f32),
            (max_x as f32, min_y as f32),
            (min_x as f32, max_y as f32),
            (max_x as f32, max_y as f32),
        ];

        let mut min_proj = f32::INFINITY;
        let mut max_proj = f32::NEG_INFINITY;
        for (cx, cy) in corners {
            let p = cx * dir_x + cy * dir_y;
            min_proj = min_proj.min(p);
            max_proj = max_proj.max(p);
        }

        let span = max_proj - min_proj;
        let inv_span = if span > 1e-5 { 1.0 / span } else { 0.0 };

        Self {
            dir_x,
            dir_y,
            min_proj,
            inv_span,
        }
    }

    #[inline]
    fn eval(&self, x: f32, y: f32) -> f32 {
        ((x * self.dir_x + y * self.dir_y - self.min_proj) * self.inv_span).clamp(0.0, 1.0)
    }
}

/// Dilates a single-channel coverage mask with a smooth circular kernel of radius `radius`.
fn dilate_circular(mask: &[f32], width: u32, height: u32, radius: u32) -> Vec<f32> {
    let w = width as usize;
    let h = height as usize;
    let mut out = mask.to_vec();
    if radius == 0 || w == 0 || h == 0 {
        return out;
    }

    let r = radius as i32;
    let r_f = radius as f32;
    let mut kernel = Vec::new();
    for dy in -r..=r {
        for dx in -r..=r {
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            if dist <= r_f + 0.5 {
                let weight = (r_f + 0.5 - dist).clamp(0.0, 1.0);
                kernel.push((dx, dy, weight));
            }
        }
    }

    let lit_count = mask.iter().filter(|&&c| c > 0.0).count();
    if lit_count == 0 {
        return out;
    }

    // Direct anti-aliased circular scatter for typical workloads.
    if lit_count.saturating_mul(kernel.len()) <= 4_000_000 {
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let cov = mask[row + x];
                if cov <= 0.0 {
                    continue;
                }
                let xi = x as i32;
                let yi = y as i32;
                for &(dx, dy, weight) in &kernel {
                    let nx = xi + dx;
                    let ny = yi + dy;
                    if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                        let nidx = ny as usize * w + nx as usize;
                        let v = cov * weight;
                        if v > out[nidx] {
                            out[nidx] = v;
                        }
                    }
                }
            }
        }
        return out;
    }

    // Exact O(W * H) Euclidean distance transform fallback for very large canvases & radii.
    let dist_sq = euclidean_distance_sq(mask, w, h);
    for (idx, &d2) in dist_sq.iter().enumerate() {
        let dist = d2.sqrt();
        if dist <= r_f + 0.5 {
            let cov = (r_f + 0.5 - dist).clamp(0.0, 1.0);
            if cov > out[idx] {
                out[idx] = cov;
            }
        }
    }
    out
}

/// Computes exact squared Euclidean distance from every pixel to the nearest foreground pixel.
fn euclidean_distance_sq(mask: &[f32], w: usize, h: usize) -> Vec<f32> {
    const INF: f32 = 1e9;
    let mut f = vec![INF; w * h];
    for (dst, &src) in f.iter_mut().zip(mask.iter()) {
        if src >= 0.5 {
            *dst = 0.0;
        }
    }

    let max_dim = w.max(h);
    let mut v = vec![0usize; max_dim];
    let mut z = vec![0.0f32; max_dim + 1];
    let mut line_in = vec![0.0f32; max_dim];
    let mut line_out = vec![0.0f32; max_dim];

    // Pass 1: transform columns.
    for x in 0..w {
        for y in 0..h {
            line_in[y] = f[y * w + x];
        }
        edt_1d(&line_in[..h], &mut line_out[..h], &mut v, &mut z);
        for y in 0..h {
            f[y * w + x] = line_out[y];
        }
    }

    // Pass 2: transform rows.
    for y in 0..h {
        let row = y * w;
        line_in[..w].copy_from_slice(&f[row..row + w]);
        edt_1d(&line_in[..w], &mut line_out[..w], &mut v, &mut z);
        f[row..row + w].copy_from_slice(&line_out[..w]);
    }

    f
}

/// Felzenszwalb & Huttenlocher 1D squared Euclidean distance transform in O(N).
fn edt_1d(f: &[f32], d: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let mut k = 0usize;
    v[0] = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;

    for q in 1..n {
        let mut s = ((f[q] + (q * q) as f32) - (f[v[k]] + (v[k] * v[k]) as f32))
            / (2.0 * (q as f32 - v[k] as f32));
        while k > 0 && s <= z[k] {
            k -= 1;
            s = ((f[q] + (q * q) as f32) - (f[v[k]] + (v[k] * v[k]) as f32))
                / (2.0 * (q as f32 - v[k] as f32));
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f32::INFINITY;
    }

    let mut k = 0usize;
    for (q, dst) in d.iter_mut().enumerate().take(n) {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let diff = q as f32 - v[k] as f32;
        *dst = diff * diff + f[v[k]];
    }
}

/// Unpacks a `0xRRGGBBAA` color and multiplies its alpha by `opacity_pct` (`0..=100`).
#[inline]
fn unpack_rgba(packed: u32, opacity_pct: u32) -> [f32; 4] {
    let r = ((packed >> 24) & 0xFF) as f32 / 255.0;
    let g = ((packed >> 16) & 0xFF) as f32 / 255.0;
    let b = ((packed >> 8) & 0xFF) as f32 / 255.0;
    let a = (packed & 0xFF) as f32 / 255.0;
    let op = opacity_pct.min(100) as f32 / 100.0;
    [r, g, b, (a * op).clamp(0.0, 1.0)]
}

/// Linearly interpolates two straight-alpha RGBA colors by `t` in `[0.0, 1.0]`.
#[inline]
fn lerp_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let inv = 1.0 - t;
    [
        a[0] * inv + b[0] * t,
        a[1] * inv + b[1] * t,
        a[2] * inv + b[2] * t,
        a[3] * inv + b[3] * t,
    ]
}

/// Composites a straight-alpha source color with `coverage` over a premultiplied destination pixel.
#[inline]
fn blend_over_premul(dst: [f32; 4], src_straight: [f32; 4], coverage: f32) -> [f32; 4] {
    let sa = (src_straight[3] * coverage).clamp(0.0, 1.0);
    if sa <= 0.0 {
        return dst;
    }
    let inv = 1.0 - sa;
    [
        src_straight[0] * sa + dst[0] * inv,
        src_straight[1] * sa + dst[1] * inv,
        src_straight[2] * sa + dst[2] * inv,
        sa + dst[3] * inv,
    ]
}

/// Looks up the 5×7 bitmap glyph rows for any Unicode character (ASCII `0x20..=0x7E` + fallback box).
fn bitmap_glyph_rows(ch: char) -> [u8; 7] {
    let code = ch as u32;
    if (0x20..=0x7E).contains(&code) {
        BITMAP_FONT_5X7[(code - 0x20) as usize]
    } else {
        // Fallback replacement glyph (hollow rectangle) for non-ASCII characters.
        [
            0b11111, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11111,
        ]
    }
}

/// Built-in 5×7 ASCII bitmap font (`0x20` space through `0x7E` tilde).
///
/// Each glyph consists of 7 rows where bit 4 is the leftmost column and bit 0 is the rightmost.
const BITMAP_FONT_5X7: [[u8; 7]; 95] = [
    // 0x20 ' ' .. 0x2F '/' (16 glyphs)
    [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000], // ' '
    [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100], // '!'
    [0b01010, 0b01010, 0b01010, 0b00000, 0b00000, 0b00000, 0b00000], // '"'
    [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010], // '#'
    [0b00100, 0b01111, 0b10100, 0b01110, 0b00101, 0b11110, 0b00100], // '$'
    [0b11001, 0b11010, 0b00010, 0b00100, 0b01000, 0b01011, 0b10011], // '%'
    [0b01100, 0b10010, 0b10100, 0b01000, 0b10101, 0b10010, 0b01101], // '&'
    [0b00100, 0b00100, 0b01000, 0b00000, 0b00000, 0b00000, 0b00000], // '\''
    [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010], // '('
    [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000], // ')'
    [0b00000, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0b00000], // '*'
    [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000], // '+'
    [0b00000, 0b00000, 0b00000, 0b00000, 0b00110, 0b00100, 0b01000], // ','
    [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000], // '-'
    [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100], // '.'
    [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000], // '/'
    // 0x30 '0' .. 0x39 '9' (10 glyphs)
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110], // '0'
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // '1'
    [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111], // '2'
    [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110], // '3'
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010], // '4'
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110], // '5'
    [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110], // '6'
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000], // '7'
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110], // '8'
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100], // '9'
    // 0x3A ':' .. 0x40 '@' (7 glyphs)
    [0b00000, 0b00110, 0b00110, 0b00000, 0b00110, 0b00110, 0b00000], // ':'
    [0b00000, 0b00110, 0b00110, 0b00000, 0b00110, 0b00100, 0b01000], // ';'
    [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010], // '<'
    [0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000], // '='
    [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000], // '>'
    [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100], // '?'
    [0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110], // '@'
    // 0x41 'A' .. 0x5A 'Z' (26 glyphs)
    [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001], // 'A'
    [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110], // 'B'
    [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110], // 'C'
    [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100], // 'D'
    [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111], // 'E'
    [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000], // 'F'
    [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111], // 'G'
    [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001], // 'H'
    [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // 'I'
    [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100], // 'J'
    [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001], // 'K'
    [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111], // 'L'
    [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001], // 'M'
    [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001], // 'N'
    [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110], // 'O'
    [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000], // 'P'
    [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101], // 'Q'
    [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001], // 'R'
    [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110], // 'S'
    [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100], // 'T'
    [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110], // 'U'
    [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100], // 'V'
    [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001], // 'W'
    [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001], // 'X'
    [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100], // 'Y'
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111], // 'Z'
    // 0x5B '[' .. 0x60 '`' (6 glyphs)
    [0b01110, 0b01000, 0b01000, 0b01000, 0b01000, 0b01000, 0b01110], // '['
    [0b10000, 0b01000, 0b01000, 0b00100, 0b00010, 0b00010, 0b00001], // '\\'
    [0b01110, 0b00010, 0b00010, 0b00010, 0b00010, 0b00010, 0b01110], // ']'
    [0b00100, 0b01010, 0b10001, 0b00000, 0b00000, 0b00000, 0b00000], // '^'
    [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111], // '_'
    [0b01000, 0b00100, 0b00010, 0b00000, 0b00000, 0b00000, 0b00000], // '`'
    // 0x61 'a' .. 0x7A 'z' (26 glyphs)
    [0b00000, 0b00000, 0b01110, 0b00001, 0b01111, 0b10001, 0b01111], // 'a'
    [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b11110], // 'b'
    [0b00000, 0b00000, 0b01110, 0b10001, 0b10000, 0b10001, 0b01110], // 'c'
    [0b00001, 0b00001, 0b01111, 0b10001, 0b10001, 0b10001, 0b01111], // 'd'
    [0b00000, 0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110], // 'e'
    [0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000], // 'f'
    [0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110], // 'g'
    [0b10000, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001], // 'h'
    [0b00100, 0b00000, 0b01100, 0b00100, 0b00100, 0b00100, 0b01110], // 'i'
    [0b00010, 0b00000, 0b00110, 0b00010, 0b00010, 0b10010, 0b01100], // 'j'
    [0b10000, 0b10000, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010], // 'k'
    [0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // 'l'
    [0b00000, 0b00000, 0b11010, 0b10101, 0b10101, 0b10101, 0b10101], // 'm'
    [0b00000, 0b00000, 0b11110, 0b10001, 0b10001, 0b10001, 0b10001], // 'n'
    [0b00000, 0b00000, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110], // 'o'
    [0b00000, 0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000], // 'p'
    [0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b00001], // 'q'
    [0b00000, 0b00000, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000], // 'r'
    [0b00000, 0b00000, 0b01111, 0b10000, 0b01110, 0b00001, 0b11110], // 's'
    [0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110], // 't'
    [0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b10011, 0b01101], // 'u'
    [0b00000, 0b00000, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100], // 'v'
    [0b00000, 0b00000, 0b10001, 0b10001, 0b10101, 0b10101, 0b01010], // 'w'
    [0b00000, 0b00000, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001], // 'x'
    [0b00000, 0b10001, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110], // 'y'
    [0b00000, 0b00000, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111], // 'z'
    // 0x7B '{' .. 0x7E '~' (4 glyphs)
    [0b00110, 0b01000, 0b01000, 0b10000, 0b01000, 0b01000, 0b00110], // '{'
    [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100], // '|'
    [0b01100, 0b00010, 0b00010, 0b00001, 0b00010, 0b00010, 0b01100], // '}'
    [0b00000, 0b01000, 0b10101, 0b00010, 0b00000, 0b00000, 0b00000], // '~'
];

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_valid_premultiplied(frame: &VideoFrameRgba) {
        assert_eq!(
            frame.data.len(),
            frame.width as usize * frame.height as usize * 4
        );
        for px in frame.data.chunks_exact(4) {
            let [r, g, b, a] = [px[0], px[1], px[2], px[3]];
            assert!(
                r <= a && g <= a && b <= a,
                "pixel ({r}, {g}, {b}, {a}) violates premultiplied RGBA invariant"
            );
        }
    }

    fn count_visible_pixels(frame: &VideoFrameRgba) -> usize {
        frame.data.chunks_exact(4).filter(|px| px[3] > 0).count()
    }

    #[test]
    fn text_transforms_cover_all_modes() {
        let sample = "heLLo wORLd\nfoo BAR";
        assert_eq!(TextTransform::None.apply(sample), sample);
        assert_eq!(TextTransform::Uppercase.apply(sample), "HELLO WORLD\nFOO BAR");
        assert_eq!(TextTransform::Lowercase.apply(sample), "hello world\nfoo bar");
        assert_eq!(TextTransform::Startcase.apply(sample), "Hello World\nFoo Bar");

        assert_eq!(TextTransform::from_i64(0), TextTransform::None);
        assert_eq!(TextTransform::from_i64(1), TextTransform::Uppercase);
        assert_eq!(TextTransform::from_i64(2), TextTransform::Lowercase);
        assert_eq!(TextTransform::from_i64(3), TextTransform::Startcase);
        assert_eq!(TextTransform::from_i64(99), TextTransform::None);
    }

    #[test]
    fn chatlog_mode_keeps_last_n_lines() {
        let mut src = TextSource::new();
        let mut s = Settings::new();
        s.set_str("text", "line 1\nline 2\nline 3\nline 4\nline 5\n");
        s.set_bool("chatlog", true);
        s.set_i64("chatlog_lines", 2);
        src.apply_settings(&s);

        assert_eq!(src.processed_text(), "line 4\nline 5");

        // Increasing limit beyond total line count preserves all lines.
        s.set_i64("chatlog_lines", 50);
        src.apply_settings(&s);
        assert_eq!(src.processed_text(), "line 1\nline 2\nline 3\nline 4\nline 5");
    }

    #[test]
    fn word_wrap_splits_lines_inside_extents() {
        let raster = RasterFont::Bitmap {
            pixel_size: 14.0,
            bold: false,
            italic: false,
        };
        let text = "Hello world from ROBS text renderer";
        let wrapped = wrap_lines(text, &raster, Some(100.0));
        assert!(
            wrapped.len() >= 3,
            "expected text to wrap into at least 3 lines, got {wrapped:?}"
        );
        for line in &wrapped {
            assert!(
                raster.measure_line(line) <= 100.0 + 1e-3,
                "wrapped line {line:?} exceeded 100px limit"
            );
        }

        // Single overlong token breaks cleanly across multiple lines without looping.
        let long_word = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let broken = wrap_lines(long_word, &raster, Some(48.0));
        assert!(broken.len() >= 4, "long word should break into multiple lines");
        assert_eq!(broken.concat(), long_word);

        // Without a wrap width, single-paragraph text stays on one line.
        let unwrapped = wrap_lines(text, &raster, None);
        assert_eq!(unwrapped, vec![text.to_owned()]);
    }

    #[test]
    fn renders_non_empty_premultiplied_pixels() {
        let mut src = TextSource::new();
        let mut s = Settings::new();
        s.set_str("text", "ROBS Studio");
        src.apply_settings(&s);

        let frame = src.video_frame().expect("frame should be produced");
        assert!(frame.width > 10 && frame.height > 10);
        assert_eq!(frame.generation, 1);
        assert_valid_premultiplied(frame);

        let visible = count_visible_pixels(frame);
        assert!(
            visible > 50,
            "expected visible rendered glyph pixels, got {visible}"
        );
    }

    #[test]
    fn chinese_text_renders_non_empty_premultiplied_pixels() {
        let mut src = TextSource::new();
        let mut s = Settings::new();
        s.set_str("text", "你好世界 ROBS 直播");
        src.apply_settings(&s);

        let frame = src.video_frame().expect("Chinese text frame should be produced");
        assert!(frame.width > 10 && frame.height > 10);
        assert_valid_premultiplied(frame);

        let visible = count_visible_pixels(frame);
        assert!(
            visible > 50,
            "expected visible rendered Chinese glyph pixels, got {visible}"
        );
    }

    #[test]
    fn bitmap_fallback_renders_visible_pixels_with_decorations() {
        let mut src = TextSource::new();
        let mut s = Settings::new();
        s.set_str("text", "Hi! 0123 ~");
        s.set_font(
            "font",
            &FontDesc {
                face: "NonExistentFontXYZ".into(),
                style: String::new(),
                size: 28,
                bold: true,
                italic: true,
                underline: true,
                strikeout: true,
            },
        );
        src.apply_settings(&s);
        src.set_force_bitmap_fallback(true);

        let frame = src.video_frame().expect("bitmap fallback frame");
        assert_valid_premultiplied(frame);
        assert!(
            count_visible_pixels(frame) > 100,
            "bitmap fallback must produce visible pixels"
        );
    }

    #[test]
    fn outline_drop_shadow_and_background_box_render_correctly() {
        // Baseline plain white text.
        let mut plain = TextSource::new();
        let mut s = Settings::new();
        s.set_str("text", "OBS");
        s.set_font(
            "font",
            &FontDesc {
                size: 32,
                ..FontDesc::default()
            },
        );
        plain.apply_settings(&s);
        plain.set_force_bitmap_fallback(true);
        let plain_frame = plain.video_frame().expect("plain frame").clone();
        let plain_vis = count_visible_pixels(&plain_frame);

        // Enable red outline of radius 3.
        s.set_bool("outline", true);
        s.set_i64("outline_size", 3);
        s.set_color("outline_color", 0xFF00_00FF);
        s.set_i64("outline_opacity", 100);
        plain.apply_settings(&s);
        plain.set_force_bitmap_fallback(true);
        let outlined_frame = plain.video_frame().expect("outlined frame").clone();
        assert_valid_premultiplied(&outlined_frame);
        let outlined_vis = count_visible_pixels(&outlined_frame);
        assert!(
            outlined_vis > plain_vis,
            "outline must expand covered pixel area ({outlined_vis} <= {plain_vis})"
        );
        // Must contain pure-reddish outline pixels (r > g && r > b).
        let red_outline_pixels = outlined_frame
            .data
            .chunks_exact(4)
            .filter(|px| px[3] > 128 && px[0] > px[1].saturating_add(40) && px[0] > px[2].saturating_add(40))
            .count();
        assert!(
            red_outline_pixels > 20,
            "expected visible red outline ring pixels, got {red_outline_pixels}"
        );

        // Enable drop shadow on top of outline.
        s.set_bool("drop_shadow", true);
        plain.apply_settings(&s);
        plain.set_force_bitmap_fallback(true);
        let shadow_frame = plain.video_frame().expect("shadow frame").clone();
        assert_valid_premultiplied(&shadow_frame);
        assert!(
            count_visible_pixels(&shadow_frame) > outlined_vis,
            "drop shadow should add extra covered pixels"
        );

        // Enable semi-transparent blue background box across custom extents.
        s.set_bool("extents", true);
        s.set_i64("extents_cx", 200);
        s.set_i64("extents_cy", 80);
        s.set_color("bk_color", 0x0000_FFFF);
        s.set_i64("bk_opacity", 50);
        plain.apply_settings(&s);
        plain.set_force_bitmap_fallback(true);
        let bg_frame = plain.video_frame().expect("bg frame");
        assert_eq!((bg_frame.width, bg_frame.height), (200, 80));
        assert_valid_premultiplied(bg_frame);
        // Top-left corner pixel (0, 0) should be 50%-alpha premultiplied blue (~0, 0, 128, 128).
        let corner = &bg_frame.data[0..4];
        assert!(corner[0] <= 2 && corner[1] <= 2);
        assert!((120..=135).contains(&corner[2]), "corner blue = {}", corner[2]);
        assert!((120..=135).contains(&corner[3]), "corner alpha = {}", corner[3]);
    }

    #[test]
    fn vertical_gradient_blends_from_top_color_to_bottom_color() {
        let mut src = TextSource::new();
        let mut s = Settings::new();
        s.set_str("text", "HHHH");
        s.set_font(
            "font",
            &FontDesc {
                size: 42,
                ..FontDesc::default()
            },
        );
        s.set_color("color", 0xFF00_00FF); // Red at top
        s.set_bool("gradient", true);
        s.set_color("gradient_color", 0x0000_FFFF); // Blue at bottom
        s.set_i64("gradient_opacity", 100);
        s.set_f64("gradient_dir", 90.0); // Top-to-bottom
        src.apply_settings(&s);
        src.set_force_bitmap_fallback(true);

        let frame = src.video_frame().expect("gradient frame");
        assert_valid_premultiplied(frame);

        let mut top_red_sum = 0u64;
        let mut top_blue_sum = 0u64;
        let mut bot_red_sum = 0u64;
        let mut bot_blue_sum = 0u64;
        let mid_y = frame.height / 2;

        for y in 0..frame.height {
            for x in 0..frame.width {
                let idx = (y as usize * frame.width as usize + x as usize) * 4;
                let a = frame.data[idx + 3];
                if a > 128 {
                    if y < mid_y {
                        top_red_sum += u64::from(frame.data[idx]);
                        top_blue_sum += u64::from(frame.data[idx + 2]);
                    } else {
                        bot_red_sum += u64::from(frame.data[idx]);
                        bot_blue_sum += u64::from(frame.data[idx + 2]);
                    }
                }
            }
        }

        assert!(top_red_sum > top_blue_sum, "top half should be predominantly red");
        assert!(bot_blue_sum > bot_red_sum, "bottom half should be predominantly blue");
    }

    #[test]
    fn horizontal_and_vertical_alignment_position_glyphs() {
        let centroid = |align: &str, valign: &str| -> (f64, f64) {
            let mut src = TextSource::new();
            let mut s = Settings::new();
            s.set_str("text", "A");
            s.set_font("font", &FontDesc { size: 24, ..FontDesc::default() });
            s.set_bool("extents", true);
            s.set_i64("extents_cx", 240);
            s.set_i64("extents_cy", 120);
            s.set_str("align", align);
            s.set_str("valign", valign);
            src.apply_settings(&s);
            src.set_force_bitmap_fallback(true);

            let f = src.video_frame().expect("aligned frame");
            let (mut sx, mut sy, mut sw) = (0.0f64, 0.0f64, 0.0f64);
            for y in 0..f.height {
                for x in 0..f.width {
                    let a = f64::from(f.data[(y as usize * f.width as usize + x as usize) * 4 + 3]);
                    sx += f64::from(x) * a;
                    sy += f64::from(y) * a;
                    sw += a;
                }
            }
            assert!(sw > 0.0);
            (sx / sw, sy / sw)
        };

        let (lx, _) = centroid("left", "top");
        let (cx, _) = centroid("center", "top");
        let (rx, _) = centroid("right", "top");
        assert!(lx < cx && cx < rx, "expected left ({lx}) < center ({cx}) < right ({rx})");

        let (_, ty) = centroid("left", "top");
        let (_, cy) = centroid("left", "center");
        let (_, by) = centroid("left", "bottom");
        assert!(ty < cy && cy < by, "expected top ({ty}) < center ({cy}) < bottom ({by})");
    }

    #[test]
    fn file_hot_reload_reloads_every_one_second() {
        let unique = format!(
            "robs_text_hot_reload_{}_{}.txt",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = std::env::temp_dir().join(unique);
        fs::write(&path, "Initial Text").expect("write initial temp file");

        let mut src = TextSource::new();
        let mut s = Settings::new();
        s.set_bool("read_from_file", true);
        s.set_str("file", path.to_string_lossy().as_ref());
        src.apply_settings(&s);

        assert_eq!(src.processed_text(), "Initial Text");
        let gen1 = src.video_frame().expect("initial file frame").generation;

        // Modify file with different length so mtime/size change is guaranteed immediately.
        fs::write(&path, "Updated Hot-Reloaded Text!").expect("update temp file");

        // Tick less than 1.0s: should not poll yet.
        src.tick(0.5);
        assert_eq!(src.processed_text(), "Initial Text");
        assert_eq!(src.video_frame().expect("frame").generation, gen1);

        // Tick across the 1.0s poll threshold: must reload and increment generation.
        src.tick(0.6);
        assert_eq!(src.processed_text(), "Updated Hot-Reloaded Text!");
        let gen2 = src.video_frame().expect("reloaded frame").generation;
        assert!(gen2 > gen1, "generation must increment on hot-reload");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn property_schema_and_defaults_match_contract() {
        let src = TextSource::new();
        assert_eq!(src.type_id(), "text_source");
        assert_eq!(src.display_name(), "Text");
        assert_eq!(
            src.caps(),
            SourceCaps::VIDEO | SourceCaps::CUSTOM_DRAW | SourceCaps::SRGB
        );

        let defaults = src.default_settings();
        assert_eq!(defaults.get_font("font"), FontDesc::default());
        assert_eq!(defaults.get_color("color"), DEFAULT_TEXT_COLOR);
        assert_eq!(defaults.get_i64("opacity"), 100);
        assert!((defaults.get_f64("gradient_dir") - 90.0).abs() < 1e-9);
        assert_eq!(defaults.get_i64("bk_opacity"), 0);
        assert_eq!(defaults.get_str("align"), "left");
        assert_eq!(defaults.get_str("valign"), "top");
        assert_eq!(defaults.get_i64("outline_size"), 2);
        assert_eq!(defaults.get_color("outline_color"), DEFAULT_BLACK_COLOR);
        assert_eq!(defaults.get_i64("outline_opacity"), 100);
        assert_eq!(defaults.get_i64("chatlog_lines"), 6);
        assert!(defaults.get_bool("extents_wrap"));

        let schema = src.property_schema();
        for key in [
            "font",
            "read_from_file",
            "file",
            "text",
            "transform",
            "color",
            "opacity",
            "gradient",
            "gradient_color",
            "gradient_opacity",
            "gradient_dir",
            "bk_color",
            "bk_opacity",
            "align",
            "valign",
            "outline",
            "outline_size",
            "outline_color",
            "outline_opacity",
            "drop_shadow",
            "chatlog",
            "chatlog_lines",
            "extents",
            "extents_cx",
            "extents_cy",
            "extents_wrap",
        ] {
            assert!(
                schema.find(key).is_some(),
                "property schema missing expected key `{key}`"
            );
        }
    }
}
