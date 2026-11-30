//! Shared professional export specification, validation, built-in presets and user preset helpers.
//!
//! Used by the desktop export dialog, `grainy-cli`, `grainy-mcp`, `grainy-service`, `grainy-engine`
//! and `grainy-codecs` so all entry points validate the same fields and write identical files.

use serde_json::{json, Map, Value};

/// Stable list of export formats supported by the app and presets.
pub const EXPORT_FORMATS: [&str; 10] = [
    "JPEG",
    "AVIF",
    "JPEG XL",
    "PNG",
    "PNG 16-bit",
    "TIFF 16-bit",
    "TIFF 8-bit",
    "TIFF HDR 32-bit",
    "Original",
    "AVIF HDR 10-bit",
];

/// Built-in output colour space choices.
pub const EXPORT_COLOR_SPACES: [&str; 4] = ["sRGB", "Adobe RGB", "Display P3", "ProPhoto RGB"];

/// Catalogue preference key holding saved user export presets.
pub const EXPORT_PRESETS_PREFERENCE: &str = "export_presets";

/// Default filename pattern.
pub const DEFAULT_NAMING: &str = "{stem}_grainy";

/// Minimum allowed JPEG file-size target in KiB (1 KiB = 1024 bytes).
pub const MIN_SIZE_LIMIT_KB: u32 = 1;
/// Maximum allowed JPEG file-size target in KiB.
pub const MAX_SIZE_LIMIT_KB: u32 = 1_000_000;
/// Minimum allowed output quality when searching for a JPEG size limit.
pub const MIN_SIZE_LIMIT_QUALITY: u32 = 10;
/// Allowed paper output resolution range (pixels per inch).
pub const MIN_PAPER_PPI: u32 = 72;
pub const MAX_PAPER_PPI: u32 = 1200;
pub const DEFAULT_PAPER_PPI: u32 = 300;
/// Maximum starting sequence number.
pub const MAX_SEQUENCE_START: u32 = 999_999;

/// Lossless TIFF compression options for 8-bit and 16-bit TIFF files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TiffCompression {
    /// Uncompressed TIFF (default, matches v0.6.0 byte-for-byte).
    #[default]
    None,
    /// Lossless LZW with horizontal differencing predictor for 8- and 16-bit integer samples.
    Lzw,
    /// Lossless ZIP (Deflate) with horizontal differencing predictor for 8- and 16-bit integer samples.
    Zip,
}

impl TiffCompression {
    pub const ALL: [Self; 3] = [Self::None, Self::Lzw, Self::Zip];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Lzw => "lzw",
            Self::Zip => "zip",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "none" | "uncompressed" => Some(Self::None),
            "lzw" => Some(Self::Lzw),
            "zip" | "deflate" => Some(Self::Zip),
            _ => None,
        }
    }
}

/// Target medium for post-resize output sharpening.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SharpenMedia {
    #[default]
    None,
    Screen,
    MattePaper,
    GlossyPaper,
}

impl SharpenMedia {
    pub const ALL: [Self; 4] = [Self::None, Self::Screen, Self::MattePaper, Self::GlossyPaper];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Screen => "screen",
            Self::MattePaper => "matte_paper",
            Self::GlossyPaper => "glossy_paper",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Some(Self::None),
            "screen" => Some(Self::Screen),
            "matte" | "matte_paper" | "matte-paper" => Some(Self::MattePaper),
            "glossy" | "glossy_paper" | "glossy-paper" => Some(Self::GlossyPaper),
            _ => None,
        }
    }

    pub fn is_paper(self) -> bool {
        matches!(self, Self::MattePaper | Self::GlossyPaper)
    }
}

/// Strength level for output sharpening.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SharpenAmount {
    Low,
    #[default]
    Standard,
    High,
}

impl SharpenAmount {
    pub const ALL: [Self; 3] = [Self::Low, Self::Standard, Self::High];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Standard => "standard",
            Self::High => "high",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "standard" | "medium" => Some(Self::Standard),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Post-resize output sharpening parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputSharpen {
    pub media: SharpenMedia,
    pub amount: SharpenAmount,
    /// Print resolution in pixels per inch (72..=1200, default 300) used when `media` is paper.
    pub resolution_ppi: u32,
}

impl Default for OutputSharpen {
    fn default() -> Self {
        Self { media: SharpenMedia::None, amount: SharpenAmount::Standard, resolution_ppi: DEFAULT_PAPER_PPI }
    }
}

impl OutputSharpen {
    pub fn is_enabled(&self) -> bool {
        self.media != SharpenMedia::None
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(MIN_PAPER_PPI..=MAX_PAPER_PPI).contains(&self.resolution_ppi) {
            return Err(format!(
                "output sharpening resolution must be between {MIN_PAPER_PPI} and {MAX_PAPER_PPI} PPI"
            ));
        }
        Ok(())
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("media".into(), Value::String(self.media.as_str().into()));
        obj.insert("amount".into(), Value::String(self.amount.as_str().into()));
        if self.media.is_paper() || self.resolution_ppi != DEFAULT_PAPER_PPI {
            obj.insert("resolution_ppi".into(), Value::from(self.resolution_ppi));
        }
        Value::Object(obj)
    }

    pub fn from_json(value: &Value) -> Result<Self, String> {
        let obj = value.as_object().ok_or_else(|| "output_sharpen must be an object".to_owned())?;
        let media = match obj.get("media") {
            Some(v) => v
                .as_str()
                .and_then(SharpenMedia::parse)
                .ok_or_else(|| "output_sharpen.media must be none, screen, matte_paper or glossy_paper".to_owned())?,
            None => SharpenMedia::None,
        };
        let amount = match obj.get("amount") {
            Some(v) => v
                .as_str()
                .and_then(SharpenAmount::parse)
                .ok_or_else(|| "output_sharpen.amount must be low, standard or high".to_owned())?,
            None => SharpenAmount::Standard,
        };
        let resolution_ppi = match obj.get("resolution_ppi") {
            Some(v) => v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| "output_sharpen.resolution_ppi must be an integer".to_owned())?,
            None => DEFAULT_PAPER_PPI,
        };
        let sharpen = Self { media, amount, resolution_ppi };
        sharpen.validate()?;
        Ok(sharpen)
    }
}

/// Watermark kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WatermarkKind {
    #[default]
    None,
    Text,
    Image,
}

impl WatermarkKind {
    pub const ALL: [Self; 3] = [Self::None, Self::Text, Self::Image];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Text => "text",
            Self::Image => "image",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Some(Self::None),
            "text" => Some(Self::Text),
            "image" | "png" => Some(Self::Image),
            _ => None,
        }
    }
}

/// 9-point watermark anchor position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WatermarkAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    #[default]
    BottomRight,
}

impl WatermarkAnchor {
    pub const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Center,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TopLeft => "top_left",
            Self::TopCenter => "top_center",
            Self::TopRight => "top_right",
            Self::MiddleLeft => "middle_left",
            Self::Center => "center",
            Self::MiddleRight => "middle_right",
            Self::BottomLeft => "bottom_left",
            Self::BottomCenter => "bottom_center",
            Self::BottomRight => "bottom_right",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "top_left" | "top-left" | "tl" => Some(Self::TopLeft),
            "top_center" | "top-center" | "tc" => Some(Self::TopCenter),
            "top_right" | "top-right" | "tr" => Some(Self::TopRight),
            "middle_left" | "middle-left" | "ml" => Some(Self::MiddleLeft),
            "center" | "middle_center" | "mc" => Some(Self::Center),
            "middle_right" | "middle-right" | "mr" => Some(Self::MiddleRight),
            "bottom_left" | "bottom-left" | "bl" => Some(Self::BottomLeft),
            "bottom_center" | "bottom-center" | "bc" => Some(Self::BottomCenter),
            "bottom_right" | "bottom-right" | "br" => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Bundled font choices for text watermarks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WatermarkFont {
    /// Bundled Ubuntu Light (`epaint_default_fonts`).
    #[default]
    Sans,
    /// Bundled Aileron Regular (`pillow-default-font.ttf`).
    Clean,
    /// Bundled Hack Regular monospace (`epaint_default_fonts`).
    Mono,
}

impl WatermarkFont {
    pub const ALL: [Self; 3] = [Self::Sans, Self::Clean, Self::Mono];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sans => "sans",
            Self::Clean => "clean",
            Self::Mono => "mono",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "sans" | "ubuntu" | "ubuntu_light" => Some(Self::Sans),
            "clean" | "aileron" | "regular" => Some(Self::Clean),
            "mono" | "hack" | "monospace" => Some(Self::Mono),
            _ => None,
        }
    }
}

/// Format an sRGB 8-bit colour as `#RRGGBB`.
pub fn format_hex_color(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

/// Parse `#RRGGBB` or `RRGGBB` into 8-bit sRGB `[r, g, b]`.
pub fn parse_hex_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if hex.len() != 6 || !hex.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Export watermark configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct Watermark {
    pub kind: WatermarkKind,
    pub text: String,
    pub image_path: String,
    pub anchor: WatermarkAnchor,
    /// Margin from the edge as a percentage of the photo's short edge (0.0..=25.0).
    pub inset: f32,
    /// Size relative to the photo's short edge (1.0..=50.0).
    pub size: f32,
    /// Opacity percentage (1.0..=100.0).
    pub opacity: f32,
    /// Text colour in 8-bit sRGB.
    pub color: [u8; 3],
    pub font: WatermarkFont,
}

impl Default for Watermark {
    fn default() -> Self {
        Self {
            kind: WatermarkKind::None,
            text: String::new(),
            image_path: String::new(),
            anchor: WatermarkAnchor::BottomRight,
            inset: 3.0,
            size: 5.0,
            opacity: 70.0,
            color: [255, 255, 255],
            font: WatermarkFont::Sans,
        }
    }
}

impl Watermark {
    pub fn is_enabled(&self) -> bool {
        self.kind != WatermarkKind::None
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.inset.is_finite() || !(0.0..=25.0).contains(&self.inset) {
            return Err("watermark inset must be between 0 and 25%".into());
        }
        if !self.size.is_finite() || !(1.0..=50.0).contains(&self.size) {
            return Err("watermark size must be between 1 and 50%".into());
        }
        if !self.opacity.is_finite() || !(1.0..=100.0).contains(&self.opacity) {
            return Err("watermark opacity must be between 1 and 100%".into());
        }
        match self.kind {
            WatermarkKind::None => Ok(()),
            WatermarkKind::Text => {
                let trimmed = self.text.trim();
                if trimmed.is_empty() {
                    return Err("watermark text must not be empty".into());
                }
                if trimmed.chars().count() > 200 {
                    return Err("watermark text must be at most 200 characters".into());
                }
                Ok(())
            }
            WatermarkKind::Image => {
                if self.image_path.trim().is_empty() {
                    return Err("watermark PNG image path must not be empty".into());
                }
                Ok(())
            }
        }
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("kind".into(), Value::String(self.kind.as_str().into()));
        match self.kind {
            WatermarkKind::Text => {
                obj.insert("text".into(), Value::String(self.text.clone()));
                obj.insert("color".into(), Value::String(format_hex_color(self.color)));
                obj.insert("font".into(), Value::String(self.font.as_str().into()));
            }
            WatermarkKind::Image => {
                obj.insert("image_path".into(), Value::String(self.image_path.clone()));
            }
            WatermarkKind::None => {}
        }
        obj.insert("anchor".into(), Value::String(self.anchor.as_str().into()));
        obj.insert("inset".into(), json!(f64::from(self.inset)));
        obj.insert("size".into(), json!(f64::from(self.size)));
        obj.insert("opacity".into(), json!(f64::from(self.opacity)));
        Value::Object(obj)
    }

    pub fn from_json(value: &Value) -> Result<Self, String> {
        let obj = value.as_object().ok_or_else(|| "watermark must be an object".to_owned())?;
        let kind = match obj.get("kind") {
            Some(v) => v
                .as_str()
                .and_then(WatermarkKind::parse)
                .ok_or_else(|| "watermark.kind must be none, text or image".to_owned())?,
            None => WatermarkKind::None,
        };
        let mut wm = Self { kind, ..Self::default() };
        if let Some(v) = obj.get("text") {
            wm.text = v.as_str().ok_or_else(|| "watermark.text must be a string".to_owned())?.to_owned();
        }
        if let Some(v) = obj.get("image_path") {
            wm.image_path = v.as_str().ok_or_else(|| "watermark.image_path must be a string".to_owned())?.to_owned();
        }
        if let Some(v) = obj.get("anchor") {
            wm.anchor =
                v.as_str().and_then(WatermarkAnchor::parse).ok_or_else(|| "watermark.anchor is invalid".to_owned())?;
        }
        if let Some(v) = obj.get("inset") {
            let n = v.as_f64().ok_or_else(|| "watermark.inset must be a number".to_owned())?;
            wm.inset = n as f32;
        }
        if let Some(v) = obj.get("size") {
            let n = v.as_f64().ok_or_else(|| "watermark.size must be a number".to_owned())?;
            wm.size = n as f32;
        }
        if let Some(v) = obj.get("opacity") {
            let n = v.as_f64().ok_or_else(|| "watermark.opacity must be a number".to_owned())?;
            wm.opacity = n as f32;
        }
        if let Some(v) = obj.get("color") {
            let text = v.as_str().ok_or_else(|| "watermark.color must be a #RRGGBB hex string".to_owned())?;
            wm.color = parse_hex_color(text).ok_or_else(|| format!("watermark.color must be #RRGGBB, not {text:?}"))?;
        }
        if let Some(v) = obj.get("font") {
            wm.font = v
                .as_str()
                .and_then(WatermarkFont::parse)
                .ok_or_else(|| "watermark.font must be sans, clean or mono".to_owned())?;
        }
        wm.validate()?;
        Ok(wm)
    }
}

/// How export handles an existing destination file.
/// Original photos are never overwritten under any policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CollisionPolicy {
    /// Add `_2`, `_3`, ... so existing files stay untouched (default).
    #[default]
    Rename,
    /// Leave the existing file untouched and skip writing this photo.
    Skip,
}

impl CollisionPolicy {
    pub const ALL: [Self; 2] = [Self::Rename, Self::Skip];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rename => "rename",
            Self::Skip => "skip",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "rename" | "unique" | "number" => Some(Self::Rename),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }
}

/// Returns whether `c` is forbidden in portable filenames.
pub fn is_unsafe_filename_char(c: char) -> bool {
    "<>:\"/\\|?*".contains(c) || c < ' '
}

/// Returns whether a filename stem (before the first dot) is a reserved Windows device name.
pub fn is_windows_device_name(name: &str) -> bool {
    let base: String = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim()
        .to_ascii_uppercase()
        .chars()
        .map(|c| match c {
            '¹' => '1',
            '²' => '2',
            '³' => '3',
            other => other,
        })
        .collect();
    ascii_device(&base)
}

fn ascii_device(base: &str) -> bool {
    matches!(base, "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit()
            && base.as_bytes()[3] != b'0')
}

/// Known export filename tokens (besides `{n:02d}`..`{n:06d}`).
pub const NAMING_TOKENS: [&str; 12] =
    ["stem", "n", "custom", "date", "yyyymmdd", "year", "month", "day", "camera", "film", "preset", "export_preset"];

/// Validates an export filename template (supports both legacy and Lightroom-parity tokens).
pub fn validate_naming_template(naming: &str) -> Result<(), String> {
    let length = naming.chars().count();
    if !(1..=80).contains(&length) {
        return Err("naming template must be 1..=80 characters".into());
    }
    if naming.ends_with(['.', ' ']) {
        return Err("naming template must not end with a dot or space".into());
    }
    let mut rest = naming;
    let mut sample = String::new();
    while let Some(c) = rest.chars().next() {
        if c == '{' {
            let Some(end) = rest.find('}') else {
                return Err("unclosed '{' in naming template".into());
            };
            let field = &rest[1..end];
            let valid_n = field.len() == 5
                && field.starts_with("n:0")
                && field.ends_with('d')
                && (b'2'..=b'6').contains(&field.as_bytes()[3]);
            if !NAMING_TOKENS.contains(&field) && !valid_n {
                return Err(format!(
                    "unknown naming token {{{field}}}; allowed: {{stem}}, {{n}}, {{n:02d}}..{{n:06d}}, {{custom}}, {{date}}, {{yyyymmdd}}, {{year}}, {{month}}, {{day}}, {{camera}}, {{film}}, {{preset}}, {{export_preset}}"
                ));
            }
            sample.push_str(match field {
                "stem" => "photo",
                "custom" => "custom",
                "date" => "2026-01-01",
                "yyyymmdd" => "20260101",
                "year" => "2026",
                "month" => "01",
                "day" => "01",
                "camera" => "Camera",
                "film" => "Film",
                "preset" => "Preset",
                "export_preset" => "Web",
                _ => "001",
            });
            rest = &rest[end + 1..];
        } else if c == '}' {
            return Err("unmatched '}' in naming template".into());
        } else if is_unsafe_filename_char(c) {
            return Err(format!("naming template contains invalid filename character {c:?}"));
        } else {
            sample.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    let trimmed = sample.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || ascii_device(&trimmed.split('.').next().unwrap_or_default().trim().to_ascii_uppercase())
    {
        return Err("naming template produces an invalid filename".into());
    }
    Ok(())
}

/// Existing directory names follow the legacy service rules; Windows also reserves superscript device digits.
pub fn is_reserved_subfolder(name: &str) -> bool {
    if cfg!(windows) {
        is_windows_device_name(name)
    } else {
        ascii_device(&name.split('.').next().unwrap_or_default().trim().to_ascii_uppercase())
    }
}

/// Validates an optional single-level export subfolder name (empty = none).
pub fn validate_subfolder(subfolder: &str) -> Result<(), String> {
    if subfolder.is_empty() {
        return Ok(());
    }
    let length = subfolder.chars().count();
    if !(1..=80).contains(&length)
        || subfolder == "."
        || subfolder == ".."
        || subfolder.chars().any(is_unsafe_filename_char)
        || subfolder.ends_with(['.', ' '])
        || is_reserved_subfolder(subfolder)
    {
        return Err("subfolder must be one valid folder name without path separators".into());
    }
    Ok(())
}

/// Validates optional custom text for `{custom}`.
pub fn validate_custom_text(custom_text: &str) -> Result<(), String> {
    if custom_text.chars().count() > 80 {
        return Err("custom_text must be at most 80 characters".into());
    }
    if custom_text.chars().any(|c| is_unsafe_filename_char(c) || c.is_control()) {
        return Err("custom_text contains invalid filename characters".into());
    }
    let trimmed = custom_text.trim();
    if trimmed == "." || trimmed == ".." || is_windows_device_name(trimmed) {
        return Err("custom_text must not be a reserved name or relative path segment".into());
    }
    Ok(())
}

/// Canonical export settings shared across the app dialog, presets, CLI and MCP.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportSpec {
    pub format: String,
    pub quality: u32,
    pub jxl_lossless: bool,
    pub jxl_8bit: bool,
    pub tiff_compression: TiffCompression,
    pub max_file_size_kb: Option<u32>,
    pub longest: u32,
    pub color_space: String,
    pub keep_metadata: bool,
    pub grayscale: bool,
    pub dither: bool,
    pub output_sharpen: OutputSharpen,
    pub watermark: Watermark,
    pub naming: String,
    pub custom_text: String,
    pub sequence_start: u32,
    pub collision: CollisionPolicy,
    pub subfolder: String,
}

impl Default for ExportSpec {
    fn default() -> Self {
        Self {
            format: "JPEG".into(),
            quality: 95,
            jxl_lossless: false,
            jxl_8bit: false,
            tiff_compression: TiffCompression::None,
            max_file_size_kb: None,
            longest: 0,
            color_space: "sRGB".into(),
            keep_metadata: false,
            grayscale: true,
            dither: true,
            output_sharpen: OutputSharpen::default(),
            watermark: Watermark::default(),
            naming: DEFAULT_NAMING.into(),
            custom_text: String::new(),
            sequence_start: 1,
            collision: CollisionPolicy::Rename,
            subfolder: String::new(),
        }
    }
}

impl ExportSpec {
    /// Merge explicit format and quality choices into a preset or a caller's defaults.
    pub fn apply_format_quality(&mut self, format: Option<&str>, quality: Option<u32>, lossless: Option<bool>) {
        let switching_to_jxl = format == Some("JPEG XL") && self.format != "JPEG XL";
        if let Some(format) = format {
            self.format = format.to_owned();
        }
        if let Some(quality) = quality {
            self.quality = quality;
        }
        if self.format == "JPEG XL" {
            if let Some(mode) = lossless {
                self.jxl_lossless = mode;
            } else if quality.is_some() {
                self.jxl_lossless = false;
            } else if switching_to_jxl {
                self.jxl_lossless = true;
            }
        }
    }

    /// Whether this format is a 8-bit or 16-bit integer TIFF that supports lossless compression.
    pub fn supports_tiff_compression(format: &str) -> bool {
        matches!(format, "TIFF 8-bit" | "TIFF 16-bit")
    }

    /// Whether this format supports the JPEG file-size target.
    pub fn supports_size_limit(format: &str) -> bool {
        format == "JPEG"
    }

    /// Whether this format renders pixels and therefore supports output sharpening and watermarks.
    pub fn supports_pixel_effects(format: &str) -> bool {
        format != "Original"
    }

    /// File extension of `format` (`None` for `Original`).
    pub fn format_suffix(format: &str) -> Option<&'static str> {
        Some(match format {
            "JPEG" => ".jpg",
            "AVIF" | "AVIF HDR 10-bit" => ".avif",
            "JPEG XL" => ".jxl",
            "PNG" | "PNG 16-bit" => ".png",
            "TIFF 16-bit" | "TIFF 8-bit" | "TIFF HDR 32-bit" => ".tif",
            _ => return None,
        })
    }

    /// Validate all fields and cross-field constraints.
    /// When `strict_format_options` is true (CLI / MCP / preset save), incompatible options such as
    /// `tiff_compression` on JPEG or `watermark` on Original are rejected with a clear message.
    pub fn validate(&self, hdr_feature: bool, strict_format_options: bool) -> Result<(), String> {
        let format = self.format.as_str();
        if !EXPORT_FORMATS.contains(&format) {
            return Err(format!("unknown export format {format:?}"));
        }
        if matches!(format, "TIFF HDR 32-bit" | "AVIF HDR 10-bit") && !hdr_feature {
            return Err(format!("{format} requires HDR support"));
        }
        let min_q = if format == "JPEG XL" { 0 } else { 40 };
        if !(min_q..=100).contains(&self.quality) {
            return Err(format!("quality must be between {min_q} and 100"));
        }
        if self.longest > 30_000 {
            return Err("longest edge must be between 0 and 30000".into());
        }
        if self.color_space.trim().is_empty() {
            return Err("color_space must not be empty".into());
        }
        if format == "JPEG XL" && self.color_space != "sRGB" {
            return Err("JPEG XL supports sRGB only".into());
        }
        if let Some(kb) = self.max_file_size_kb {
            if !(MIN_SIZE_LIMIT_KB..=MAX_SIZE_LIMIT_KB).contains(&kb) {
                return Err(format!("max_file_size_kb must be between {MIN_SIZE_LIMIT_KB} and {MAX_SIZE_LIMIT_KB}"));
            }
            if strict_format_options && !Self::supports_size_limit(format) {
                return Err("max_file_size_kb is supported for JPEG format only".into());
            }
        }
        if strict_format_options
            && self.tiff_compression != TiffCompression::None
            && !Self::supports_tiff_compression(format)
        {
            return Err("tiff_compression is supported for TIFF 8-bit and TIFF 16-bit only".into());
        }
        self.output_sharpen.validate()?;
        if strict_format_options && self.output_sharpen.is_enabled() && !Self::supports_pixel_effects(format) {
            return Err("output sharpening is not available for Original + Settings".into());
        }
        self.watermark.validate()?;
        if strict_format_options && self.watermark.is_enabled() && !Self::supports_pixel_effects(format) {
            return Err("watermark is not available for Original + Settings".into());
        }
        validate_naming_template(&self.naming)?;
        validate_custom_text(&self.custom_text)?;
        if !(1..=MAX_SEQUENCE_START).contains(&self.sequence_start) {
            return Err(format!("sequence_start must be between 1 and {MAX_SEQUENCE_START}"));
        }
        validate_subfolder(&self.subfolder)?;
        Ok(())
    }

    /// Serialize to the shared JSON map format.
    /// New optional fields are omitted when at their v0.6.0 default values so older code and
    /// existing preference expectations stay untouched when new options are off.
    pub fn to_json_map(&self, folder: Option<&str>) -> Map<String, Value> {
        let mut map = Map::new();
        if let Some(folder) = folder {
            map.insert("folder".into(), Value::String(folder.to_owned()));
        }
        map.insert("format".into(), Value::String(self.format.clone()));
        map.insert("quality".into(), Value::from(self.quality));
        if self.format == "JPEG XL" {
            map.insert("jxl_lossless".into(), Value::Bool(self.jxl_lossless));
            map.insert("jxl_8bit".into(), Value::Bool(self.jxl_8bit));
        }
        map.insert("longest".into(), Value::from(self.longest));
        map.insert("color_space".into(), Value::String(self.color_space.clone()));
        map.insert("keep_metadata".into(), Value::Bool(self.keep_metadata));
        map.insert("naming".into(), Value::String(self.naming.clone()));
        map.insert("grayscale".into(), Value::Bool(self.grayscale));
        map.insert("dither".into(), Value::Bool(self.dither));
        if self.tiff_compression != TiffCompression::None {
            map.insert("tiff_compression".into(), Value::String(self.tiff_compression.as_str().into()));
        }
        if let Some(kb) = self.max_file_size_kb {
            map.insert("max_file_size_kb".into(), Value::from(kb));
        }
        if self.output_sharpen.is_enabled() {
            map.insert("output_sharpen".into(), self.output_sharpen.to_json());
        }
        if self.watermark.is_enabled() {
            map.insert("watermark".into(), self.watermark.to_json());
        }
        if !self.custom_text.is_empty() {
            map.insert("custom_text".into(), Value::String(self.custom_text.clone()));
        }
        if self.sequence_start != 1 {
            map.insert("sequence_start".into(), Value::from(self.sequence_start));
        }
        if self.collision != CollisionPolicy::Rename {
            map.insert("collision".into(), Value::String(self.collision.as_str().into()));
        }
        if !self.subfolder.is_empty() {
            map.insert("subfolder".into(), Value::String(self.subfolder.clone()));
        }
        map
    }

    /// Parse and validate from a JSON object, migrating missing fields from older v0.5/v0.6 saves.
    pub fn from_json_map(
        object: &Map<String, Value>,
        hdr_feature: bool,
        strict_color_spaces: bool,
        strict_format_options: bool,
    ) -> Result<Self, String> {
        let mut spec = Self::default();
        if let Some(v) = object.get("format") {
            spec.format = v.as_str().ok_or_else(|| "format must be a string".to_owned())?.to_owned();
        }
        if let Some(v) = object.get("quality") {
            let q = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| "quality must be an integer".to_owned())?;
            spec.quality = q;
        } else if spec.format == "JPEG XL" {
            spec.quality = 95;
        }
        if spec.format == "JPEG XL" {
            // Legacy JPEG XL saves omitted jxl_lossless and expected lossless 16-bit output.
            spec.jxl_lossless = match object.get("jxl_lossless") {
                Some(v) => v.as_bool().ok_or_else(|| "jxl_lossless must be a boolean".to_owned())?,
                None => true,
            };
            spec.jxl_8bit = match object.get("jxl_8bit") {
                Some(v) => v.as_bool().ok_or_else(|| "jxl_8bit must be a boolean".to_owned())?,
                None => false,
            };
        }
        if let Some(v) = object.get("longest") {
            spec.longest = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| "longest must be an integer".to_owned())?;
        }
        if let Some(v) = object.get("color_space") {
            let cs = v.as_str().ok_or_else(|| "color_space must be a string".to_owned())?;
            if strict_color_spaces && !EXPORT_COLOR_SPACES.contains(&cs) {
                return Err(format!("unknown color_space {cs:?}"));
            }
            spec.color_space = cs.to_owned();
        }
        if let Some(v) = object.get("keep_metadata") {
            spec.keep_metadata = v.as_bool().ok_or_else(|| "keep_metadata must be a boolean".to_owned())?;
        }
        if let Some(v) = object.get("grayscale") {
            spec.grayscale = v.as_bool().ok_or_else(|| "grayscale must be a boolean".to_owned())?;
        }
        if let Some(v) = object.get("dither") {
            spec.dither = v.as_bool().ok_or_else(|| "dither must be a boolean".to_owned())?;
        }
        if let Some(v) = object.get("naming") {
            spec.naming = v.as_str().ok_or_else(|| "naming must be a string".to_owned())?.to_owned();
        }
        if let Some(v) = object.get("tiff_compression") {
            spec.tiff_compression = v
                .as_str()
                .and_then(TiffCompression::parse)
                .ok_or_else(|| "tiff_compression must be none, lzw or zip".to_owned())?;
        }
        if let Some(v) = object.get("max_file_size_kb") {
            if !v.is_null() {
                let kb = v
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| "max_file_size_kb must be a positive integer".to_owned())?;
                spec.max_file_size_kb = Some(kb);
            }
        }
        if let Some(v) = object.get("output_sharpen") {
            if !v.is_null() {
                spec.output_sharpen = OutputSharpen::from_json(v)?;
            }
        }
        if let Some(v) = object.get("watermark") {
            if !v.is_null() {
                spec.watermark = Watermark::from_json(v)?;
            }
        }
        if let Some(v) = object.get("custom_text") {
            spec.custom_text = v.as_str().ok_or_else(|| "custom_text must be a string".to_owned())?.to_owned();
        }
        if let Some(v) = object.get("sequence_start") {
            spec.sequence_start = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| "sequence_start must be an integer".to_owned())?;
        }
        if let Some(v) = object.get("collision") {
            spec.collision = v
                .as_str()
                .and_then(CollisionPolicy::parse)
                .ok_or_else(|| "collision must be rename or skip".to_owned())?;
        }
        if let Some(v) = object.get("subfolder") {
            spec.subfolder = v.as_str().ok_or_else(|| "subfolder must be a string".to_owned())?.to_owned();
        }
        spec.validate(hdr_feature, strict_format_options)?;
        Ok(spec)
    }
}

/// A named export preset (either built-in or user-saved).
#[derive(Clone, Debug, PartialEq)]
pub struct ExportPreset {
    pub id: String,
    pub name: String,
    pub builtin: bool,
    pub spec: ExportSpec,
}

/// Built-in export presets shared across the app, CLI and MCP.
pub fn builtin_presets() -> Vec<ExportPreset> {
    vec![
        ExportPreset {
            id: "builtin.web_jpeg".into(),
            name: "Web JPEG (2048px)".into(),
            builtin: true,
            spec: ExportSpec {
                format: "JPEG".into(),
                quality: 85,
                longest: 2048,
                color_space: "sRGB".into(),
                keep_metadata: false,
                output_sharpen: OutputSharpen {
                    media: SharpenMedia::Screen,
                    amount: SharpenAmount::Standard,
                    resolution_ppi: DEFAULT_PAPER_PPI,
                },
                naming: "{stem}_web".into(),
                ..ExportSpec::default()
            },
        },
        ExportPreset {
            id: "builtin.web_500kb".into(),
            name: "Web JPEG (500 KB max)".into(),
            builtin: true,
            spec: ExportSpec {
                format: "JPEG".into(),
                quality: 90,
                max_file_size_kb: Some(500),
                longest: 2048,
                color_space: "sRGB".into(),
                keep_metadata: false,
                output_sharpen: OutputSharpen {
                    media: SharpenMedia::Screen,
                    amount: SharpenAmount::Standard,
                    resolution_ppi: DEFAULT_PAPER_PPI,
                },
                naming: "{stem}_500kb".into(),
                ..ExportSpec::default()
            },
        },
        ExportPreset {
            id: "builtin.full_jpeg".into(),
            name: "Full-Size JPEG".into(),
            builtin: true,
            spec: ExportSpec {
                format: "JPEG".into(),
                quality: 95,
                longest: 0,
                color_space: "sRGB".into(),
                keep_metadata: true,
                naming: "{stem}".into(),
                ..ExportSpec::default()
            },
        },
        ExportPreset {
            id: "builtin.print_tiff_zip".into(),
            name: "Print 16-bit TIFF (ZIP)".into(),
            builtin: true,
            spec: ExportSpec {
                format: "TIFF 16-bit".into(),
                quality: 95,
                tiff_compression: TiffCompression::Zip,
                longest: 0,
                color_space: "Adobe RGB".into(),
                keep_metadata: true,
                output_sharpen: OutputSharpen {
                    media: SharpenMedia::GlossyPaper,
                    amount: SharpenAmount::Standard,
                    resolution_ppi: 300,
                },
                naming: "{stem}_print".into(),
                ..ExportSpec::default()
            },
        },
        ExportPreset {
            id: "builtin.archive_tiff_lzw".into(),
            name: "Archival 16-bit TIFF (LZW)".into(),
            builtin: true,
            spec: ExportSpec {
                format: "TIFF 16-bit".into(),
                quality: 95,
                tiff_compression: TiffCompression::Lzw,
                longest: 0,
                color_space: "ProPhoto RGB".into(),
                keep_metadata: true,
                naming: "{stem}_archive".into(),
                ..ExportSpec::default()
            },
        },
        ExportPreset {
            id: "builtin.original".into(),
            name: "Original + Settings".into(),
            builtin: true,
            spec: ExportSpec {
                format: "Original".into(),
                quality: 95,
                longest: 0,
                color_space: "sRGB".into(),
                keep_metadata: true,
                naming: "{stem}".into(),
                ..ExportSpec::default()
            },
        },
    ]
}

fn preset_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Validates a user preset name (1..=80 chars, not conflicting with built-in names).
pub fn validate_preset_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("preset name must not be empty".into());
    }
    if trimmed.chars().count() > 80 {
        return Err("preset name must be at most 80 characters".into());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("preset name must not contain control characters".into());
    }
    let key = preset_key(trimmed);
    if builtin_presets().iter().any(|p| preset_key(&p.name) == key || preset_key(&p.id) == key) {
        return Err(format!("preset name {trimmed:?} conflicts with a built-in preset"));
    }
    Ok(trimmed.to_owned())
}

/// Load user export presets from a stored JSON preference value.
/// Invalid entries are skipped safely so corrupt entries cannot brick older libraries.
pub fn load_user_presets(stored: &Value, hdr_feature: bool) -> Vec<ExportPreset> {
    let Some(items) = stored.as_array() else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    items
        .iter()
        .filter_map(|item| parse_user_preset(item, hdr_feature))
        .filter(|preset| seen.insert(preset_key(&preset.name)))
        .collect()
}

/// Read one recognized entry without changing the stored representation.
pub fn parse_user_preset(item: &Value, hdr_feature: bool) -> Option<ExportPreset> {
    let name = validate_preset_name(item.get("name")?.as_str()?).ok()?;
    let spec = ExportSpec::from_json_map(item.get("settings")?.as_object()?, hdr_feature, true, true).ok()?;
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("user.{name}"));
    Some(ExportPreset { id, name, builtin: false, spec })
}

/// Serialize user export presets into a JSON value suitable for catalog preference storage.
pub fn save_user_presets_value(presets: &[ExportPreset]) -> Value {
    Value::Array(
        presets
            .iter()
            .filter(|p| !p.builtin)
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "settings": Value::Object(p.spec.to_json_map(None)),
                })
            })
            .collect(),
    )
}

/// All presets (built-in first, then user presets).
pub fn all_presets(user: &[ExportPreset]) -> Vec<ExportPreset> {
    let mut list = builtin_presets();
    list.extend(user.iter().filter(|p| !p.builtin).cloned());
    list
}

/// Find a preset by name or ID (case-insensitive) among built-in and user presets.
pub fn find_preset(user: &[ExportPreset], query: &str) -> Option<ExportPreset> {
    let presets = all_presets(user);
    preset_index(&presets, query).map(|i| presets[i].clone())
}

fn preset_index(presets: &[ExportPreset], query: &str) -> Option<usize> {
    let key = preset_key(query);
    presets
        .iter()
        .position(|p| preset_key(&p.id) == key)
        .or_else(|| presets.iter().position(|p| preset_key(&p.name) == key))
}

// Names and IDs share a lookup field in the dialog, CLI and MCP. Keep both unambiguous.
fn check_preset_keys(presets: &[ExportPreset], name: &str, id: &str, skip: Option<usize>) -> Result<(), String> {
    let keys = [preset_key(name), preset_key(id)];
    if presets
        .iter()
        .enumerate()
        .any(|(i, p)| Some(i) != skip && (keys.contains(&preset_key(&p.name)) || keys.contains(&preset_key(&p.id))))
    {
        return Err("preset name conflicts with another preset name or ID".into());
    }
    Ok(())
}

/// Save a new user preset or update an existing one with the same name.
pub fn upsert_user_preset(
    presets: &mut Vec<ExportPreset>,
    name: &str,
    spec: ExportSpec,
    hdr_feature: bool,
) -> Result<ExportPreset, String> {
    let clean = validate_preset_name(name)?;
    spec.validate(hdr_feature, true)?;
    let key = preset_key(&clean);
    if let Some(existing) = presets.iter_mut().find(|p| !p.builtin && preset_key(&p.name) == key) {
        existing.name = clean;
        existing.spec = spec;
        return Ok(existing.clone());
    }
    let id = format!("user.{clean}");
    check_preset_keys(presets, &clean, &id, None)?;
    let created = ExportPreset { id, name: clean, builtin: false, spec };
    presets.push(created.clone());
    Ok(created)
}

/// Rename a user preset. Rejects built-in presets and colliding target names.
pub fn rename_user_preset(
    presets: &mut [ExportPreset],
    old_name: &str,
    new_name: &str,
) -> Result<ExportPreset, String> {
    let clean_new = validate_preset_name(new_name)?;
    let new_key = preset_key(&clean_new);
    let Some(index) = preset_index(presets, old_name).filter(|&i| !presets[i].builtin) else {
        return Err(format!("user preset {old_name:?} not found"));
    };
    if presets.iter().enumerate().any(|(i, p)| i != index && !p.builtin && preset_key(&p.name) == new_key) {
        return Err(format!("a preset named {clean_new:?} already exists"));
    }
    let id = format!("user.{clean_new}");
    check_preset_keys(presets, &clean_new, &id, Some(index))?;
    presets[index].name = clean_new;
    presets[index].id = id;
    Ok(presets[index].clone())
}

/// Delete a user preset by name or ID. Only removes the preset definition; never touches exported files.
pub fn delete_user_preset(presets: &mut Vec<ExportPreset>, name: &str) -> Result<(), String> {
    let Some(index) = preset_index(presets, name).filter(|&i| !presets[i].builtin) else {
        return Err(format!("user preset {name:?} not found"));
    };
    presets.remove(index);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_or_renamed_preset_cannot_mask_another_presets_id() {
        for (first, second) in [("Print", "user.Print"), ("user.Print", "Print")] {
            let mut items = Vec::new();
            upsert_user_preset(&mut items, first, Default::default(), true).unwrap();
            assert!(upsert_user_preset(&mut items, second, Default::default(), true).is_err());
            let safe = upsert_user_preset(&mut items, "Other", Default::default(), true).unwrap();
            assert!(rename_user_preset(&mut items, &safe.id, second).is_err());
            assert_eq!(items[0].name, first);
            assert_eq!(items[1].name, "Other");
        }
    }

    #[test]
    fn incompatible_user_preset_cannot_be_saved_or_executed() {
        let spec = ExportSpec { format: "TIFF 16-bit".into(), max_file_size_kb: Some(8), ..Default::default() };
        assert!(upsert_user_preset(&mut Vec::new(), "Print", spec.clone(), true).is_err());
        let entry = json!({"name": "Print", "settings": spec.to_json_map(None)});
        assert!(parse_user_preset(&entry, true).is_none());
    }

    #[test]
    fn jxl_preset_preserves_its_mode_until_quality_or_lossless_is_overridden() {
        let mut spec = ExportSpec::default();
        spec.apply_format_quality(Some("JPEG XL"), None, None);
        assert!(spec.jxl_lossless);
        spec.apply_format_quality(None, Some(70), None);
        assert!(!spec.jxl_lossless);
        spec.apply_format_quality(Some("JPEG XL"), None, None);
        assert!(!spec.jxl_lossless);
        spec.apply_format_quality(None, Some(80), Some(true));
        assert!(spec.jxl_lossless);
        assert_eq!(spec.quality, 80);
    }

    #[test]
    fn default_spec_omits_new_fields_for_legacy_compatibility() {
        let spec = ExportSpec::default();
        let map = spec.to_json_map(Some("D:/Exports"));
        for omitted in [
            "tiff_compression",
            "max_file_size_kb",
            "output_sharpen",
            "watermark",
            "custom_text",
            "sequence_start",
            "collision",
            "subfolder",
        ] {
            assert!(!map.contains_key(omitted), "default spec should omit {omitted}");
        }
        let roundtrip = ExportSpec::from_json_map(&map, false, true, true).unwrap();
        assert_eq!(roundtrip, spec);
    }

    #[test]
    fn pro_options_round_trip_and_reject_bad_values() {
        let spec = ExportSpec {
            format: "JPEG".into(),
            quality: 88,
            max_file_size_kb: Some(400),
            longest: 2048,
            color_space: "Display P3".into(),
            keep_metadata: true,
            output_sharpen: OutputSharpen {
                media: SharpenMedia::Screen,
                amount: SharpenAmount::High,
                resolution_ppi: 300,
            },
            watermark: Watermark {
                kind: WatermarkKind::Text,
                text: "© Grainy Studio".into(),
                anchor: WatermarkAnchor::BottomLeft,
                inset: 4.5,
                size: 6.0,
                opacity: 65.0,
                color: [240, 220, 180],
                font: WatermarkFont::Mono,
                ..Watermark::default()
            },
            naming: "{date}_{custom}_{stem}_{n:03d}".into(),
            custom_text: "Seoul".into(),
            sequence_start: 10,
            collision: CollisionPolicy::Skip,
            subfolder: "delivery".into(),
            ..ExportSpec::default()
        };
        let map = spec.to_json_map(None);
        let parsed = ExportSpec::from_json_map(&map, true, true, true).unwrap();
        assert_eq!(parsed, spec);

        // Bad values must fail with clear messages.
        let bad_cases = [
            json!({"format": "JPEG", "quality": 10}),
            json!({"format": "JPEG", "max_file_size_kb": 0}),
            json!({"format": "PNG", "max_file_size_kb": 500}),
            json!({"format": "JPEG", "tiff_compression": "lzw"}),
            json!({"format": "TIFF 16-bit", "tiff_compression": "bogus"}),
            json!({"format": "Original", "output_sharpen": {"media": "screen", "amount": "standard"}}),
            json!({"format": "Original", "watermark": {"kind": "text", "text": "Hi"}}),
            json!({"format": "JPEG", "output_sharpen": {"media": "matte_paper", "amount": "high", "resolution_ppi": 10}}),
            json!({"format": "JPEG", "watermark": {"kind": "text", "text": "   "}}),
            json!({"format": "JPEG", "watermark": {"kind": "text", "text": "Hi", "opacity": 0}}),
            json!({"format": "JPEG", "watermark": {"kind": "text", "text": "Hi", "color": "not-hex"}}),
            json!({"format": "JPEG", "naming": "{unknown}"}),
            json!({"format": "JPEG", "sequence_start": 0}),
            json!({"format": "JPEG", "subfolder": "../escape"}),
            json!({"format": "JPEG", "collision": "destroy"}),
        ];
        for case in bad_cases {
            let err = ExportSpec::from_json_map(case.as_object().unwrap(), true, true, true);
            assert!(err.is_err(), "expected error for {case}");
        }
    }

    #[test]
    fn user_presets_save_update_rename_delete_and_validate_builtins() {
        for preset in builtin_presets() {
            preset.spec.validate(true, true).unwrap_or_else(|e| panic!("builtin {} invalid: {e}", preset.name));
        }
        let mut user = Vec::new();
        let spec1 = ExportSpec { format: "PNG".into(), naming: "{stem}_client".into(), ..ExportSpec::default() };
        let saved = upsert_user_preset(&mut user, "Client Proof", spec1.clone(), false).unwrap();
        assert_eq!(saved.name, "Client Proof");
        assert!(upsert_user_preset(&mut user, "Web JPEG (2048px)", spec1.clone(), false).is_err());

        // Update existing.
        let spec2 = ExportSpec { format: "TIFF 16-bit".into(), tiff_compression: TiffCompression::Zip, ..spec1 };
        upsert_user_preset(&mut user, "client proof", spec2.clone(), false).unwrap();
        assert_eq!(user.len(), 1);
        assert_eq!(user[0].spec.tiff_compression, TiffCompression::Zip);

        // Persist and reload.
        let json_val = save_user_presets_value(&user);
        let mut reloaded = load_user_presets(&json_val, false);
        assert_eq!(reloaded, user);

        // Rename and delete.
        let renamed = rename_user_preset(&mut reloaded, "client proof", "Client Master").unwrap();
        assert_eq!(renamed.name, "Client Master");
        assert!(find_preset(&reloaded, "Client Master").is_some());
        delete_user_preset(&mut reloaded, "Client Master").unwrap();
        assert!(reloaded.is_empty());
    }

    #[test]
    fn old_v060_settings_migrate_cleanly() {
        let old_jpeg = json!({
            "folder": "D:/Exports",
            "format": "JPEG",
            "quality": 90,
            "longest": 2048,
            "color_space": "sRGB",
            "keep_metadata": true,
            "naming": "{stem}_grainy"
        });
        let spec = ExportSpec::from_json_map(old_jpeg.as_object().unwrap(), false, true, true).unwrap();
        assert_eq!(spec.tiff_compression, TiffCompression::None);
        assert_eq!(spec.max_file_size_kb, None);
        assert!(!spec.output_sharpen.is_enabled());
        assert!(!spec.watermark.is_enabled());
        assert_eq!(spec.collision, CollisionPolicy::Rename);
        assert_eq!(spec.sequence_start, 1);
        assert!(spec.grayscale && spec.dither);

        let old_jxl = json!({
            "format": "JPEG XL",
            "longest": 0,
            "color_space": "sRGB",
            "keep_metadata": false,
            "naming": "{stem}"
        });
        let jxl = ExportSpec::from_json_map(old_jxl.as_object().unwrap(), false, true, true).unwrap();
        assert!(jxl.jxl_lossless);
        assert!(!jxl.jxl_8bit);
        assert_eq!(jxl.quality, 95);
    }
}
