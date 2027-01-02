//! Read-only metadata inspection for Peji.
//!
//! This module is deliberately **read-only**: it never opens a file for
//! writing and never mutates embedded metadata. It parses the metadata
//! containers Peji can display today:
//!
//! * EXIF (JPEG APP1, PNG eXIf, WebP EXIF) via `kamadak-exif`
//! * XMP (JPEG APP1, PNG iTXt/tEXt/zTXt, WebP `XMP `, PDF XMP streams,
//!   SVG `<metadata>` and optional `.xmp` sidecars) via `roxmltree`
//! * IPTC-IIM inside JPEG APP13 Photoshop IRB resources
//! * Basic file information (format, dimensions, page count, size, mtime)
//!
//! Parsing is best-effort: corrupt EXIF, malformed XMP or oversized metadata
//! blocks are skipped and reported as warnings while all other metadata keeps
//! rendering. Callers wire [`read_metadata`] to a background worker thread so
//! the UI never blocks on file I/O or XML/EXIF parsing.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use exif::{In, Tag, Value};
use roxmltree::{Document, Node};

/// Maximum size of a single metadata block (EXIF/XMP/IPTC) that will be
/// parsed. Larger blocks are skipped with a visible warning instead of
/// allocating unbounded memory or freezing the UI.
pub const MAX_METADATA_BLOCK_BYTES: usize = 1024 * 1024;

/// Maximum amount of a file read for metadata scanning. Raster metadata
/// usually lives in the first few KiB, but WebP/XMP chunks may sit after the
/// image payload; 64 MiB is a generous cap that still bounds memory use for
/// accidentally huge files (the UI decodes on its own worker with its own
/// limits).
const MAX_METADATA_FILE_BYTES: usize = 64 * 1024 * 1024;

/// Individual text values (descriptions, captions, tags) are capped after
/// parsing so a semi-valid metadata block cannot force pathological UI layout.
const MAX_TEXT_VALUE_CHARS: usize = 8192;

const EXIF_PREFIX: &[u8] = b"Exif\0\0";
const XMP_JPEG_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const XMP_PNG_KEYWORD: &[u8] = b"XML:com.adobe.xmp";
const PHOTOSHOP_PREFIX: &[u8] = b"Photoshop 3.0\0";
const IPTC_RESOURCE_ID: u16 = 0x0404;

#[derive(Debug)]
pub enum MetadataError {
    NotFound(PathBuf),
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl std::fmt::Display for MetadataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "File not found: {}", path.display()),
            Self::Io { path, source } => {
                write!(f, "Unable to read metadata from '{}': {source}", path.display())
            }
        }
    }
}

impl std::error::Error for MetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct GpsInfo {
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub altitude: Option<f64>,
}

impl GpsInfo {
    pub fn is_empty(&self) -> bool {
        self.latitude.is_none() && self.longitude.is_none() && self.altitude.is_none()
    }

    /// Exact human-readable coordinates, only called when GPS revealing was
    /// explicitly requested (`/meta gps`).
    pub fn format_coordinates(&self) -> String {
        let mut parts = Vec::new();
        if let Some(latitude) = self.latitude {
            parts.push(format!("lat {latitude:.6}"));
        }
        if let Some(longitude) = self.longitude {
            parts.push(format!("lon {longitude:.6}"));
        }
        if let Some(altitude) = self.altitude {
            parts.push(format!("alt {altitude:.1} m"));
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExifInfo {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens_model: Option<String>,
    pub aperture: Option<String>,
    pub shutter: Option<String>,
    pub iso: Option<String>,
    pub focal_length: Option<String>,
    pub taken_at: Option<String>,
    pub software: Option<String>,
    pub gps: Option<GpsInfo>,
}

impl ExifInfo {
    pub fn camera_summary(&self) -> Option<String> {
        match (&self.make, &self.model) {
            (Some(make), Some(model)) => {
                // Many phones store make "Xiaomi" and model "Xiaomi 15"; avoid
                // the duplicated "Xiaomi Xiaomi 15" without losing distinct
                // make/model pairs such as "Canon" + "EOS R5".
                if model
                    .to_ascii_lowercase()
                    .starts_with(&make.to_ascii_lowercase())
                {
                    Some(model.clone())
                } else {
                    Some(format!("{make} {model}"))
                }
            }
            (Some(make), None) => Some(make.clone()),
            (None, Some(model)) => Some(model.clone()),
            (None, None) => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.make.is_none()
            && self.model.is_none()
            && self.lens_model.is_none()
            && self.aperture.is_none()
            && self.shutter.is_none()
            && self.iso.is_none()
            && self.focal_length.is_none()
            && self.taken_at.is_none()
            && self.software.is_none()
            && self.gps.is_none()
    }
}

/// Where a displayed metadata field came from. Sidecar XMP takes precedence
/// over embedded XMP; the panel annotates each field with its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataSource {
    Embedded,
    Sidecar,
}

impl MetadataSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Embedded => "embedded",
            Self::Sidecar => "sidecar",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct XmpSources {
    pub title: Option<MetadataSource>,
    pub description: Option<MetadataSource>,
    pub creator: Option<MetadataSource>,
    pub tags: Option<MetadataSource>,
    pub rating: Option<MetadataSource>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct XmpInfo {
    pub title: Option<String>,
    pub description: Option<String>,
    pub creator: Option<String>,
    pub tags: Vec<String>,
    pub rating: Option<String>,
    pub sources: XmpSources,
}

impl XmpInfo {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.creator.is_none()
            && self.tags.is_empty()
            && self.rating.is_none()
    }

    fn merge_missing(&mut self, other: &XmpInfo) {
        if self.title.is_none() {
            self.title = other.title.clone();
            self.sources.title = other.sources.title;
        }
        if self.description.is_none() {
            self.description = other.description.clone();
            self.sources.description = other.sources.description;
        }
        if self.creator.is_none() {
            self.creator = other.creator.clone();
            self.sources.creator = other.sources.creator;
        }
        if self.tags.is_empty() {
            self.tags = other.tags.clone();
            self.sources.tags = other.sources.tags;
        }
        if self.rating.is_none() {
            self.rating = other.rating.clone();
            self.sources.rating = other.sources.rating;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct IptcInfo {
    pub title: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub keywords: Vec<String>,
    pub copyright: Option<String>,
    pub city: Option<String>,
    pub country: Option<String>,
}

impl IptcInfo {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.author.is_none()
            && self.keywords.is_empty()
            && self.copyright.is_none()
            && self.city.is_none()
            && self.country.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FileBasicInfo {
    pub format: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub dimension_unit: String,
    pub pages: Option<u32>,
    pub size_bytes: u64,
    pub modified_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileMetadata {
    pub file_name: Option<String>,
    pub basic: FileBasicInfo,
    pub exif: Option<ExifInfo>,
    pub xmp: Option<XmpInfo>,
    pub iptc: Option<IptcInfo>,
    pub warnings: Vec<String>,
}

/// One rendered label/value row. Missing metadata fields are never represented
/// by empty rows; [`FileMetadata::sections`] only emits rows that have values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataField {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataSection {
    pub title: String,
    pub fields: Vec<MetadataField>,
}

impl FileMetadata {
    /// Build display sections for the information panel and `/meta copy`.
    ///
    /// Privacy rationale: GPS coordinates can pinpoint a person's home,
    /// workplace or daily routine, and screenshots of a viewer are commonly
    /// shared. Therefore EXIF GPS is **presence-only by default** ("Yes,
    /// hidden") and exact values are emitted only when `reveal_gps` is true,
    /// which the UI toggles exclusively through the explicit `/meta gps`
    /// command. `/meta copy` uses the same flag so copying never silently
    /// leaks coordinates that the panel currently hides.
    pub fn sections(&self, reveal_gps: bool) -> Vec<MetadataSection> {
        let mut sections = Vec::new();

        let mut file_fields = Vec::new();
        if let Some(name) = &self.file_name {
            file_fields.push(field("Name", name));
        }
        file_fields.push(field("Format", &self.basic.format));
        if let (Some(width), Some(height)) = (self.basic.width, self.basic.height) {
            file_fields.push(field(
                "Dimensions",
                &format!("{width} × {height} {}", self.basic.dimension_unit),
            ));
        }
        if let Some(pages) = self.basic.pages {
            file_fields.push(field("Pages", &pages.to_string()));
        }
        file_fields.push(field("Size", &format_bytes(self.basic.size_bytes)));
        if let Some(modified) = &self.basic.modified_utc {
            file_fields.push(field("Modified", modified));
        }
        sections.push(MetadataSection {
            title: "File".to_string(),
            fields: file_fields,
        });

        if let Some(exif) = &self.exif
            && !exif.is_empty()
        {
            let mut fields = Vec::new();
            if let Some(camera) = exif.camera_summary() {
                fields.push(field("Camera", &camera));
            }
            if let Some(lens) = &exif.lens_model {
                fields.push(field("Lens", lens));
            }
            if let Some(aperture) = &exif.aperture {
                fields.push(field("Aperture", aperture));
            }
            if let Some(shutter) = &exif.shutter {
                fields.push(field("Shutter", shutter));
            }
            if let Some(iso) = &exif.iso {
                fields.push(field("ISO", iso));
            }
            if let Some(focal) = &exif.focal_length {
                fields.push(field("Focal Length", focal));
            }
            if let Some(taken_at) = &exif.taken_at {
                fields.push(field("Taken", taken_at));
            }
            if let Some(software) = &exif.software {
                fields.push(field("Software", software));
            }
            let gps_value = match &exif.gps {
                Some(gps) if reveal_gps => {
                    let coords = gps.format_coordinates();
                    if coords.is_empty() {
                        "Yes".to_string()
                    } else {
                        format!("Yes — {coords}")
                    }
                }
                Some(_) => "Yes (coordinates hidden; run /meta gps to reveal)".to_string(),
                None => "No".to_string(),
            };
            fields.push(field("GPS", &gps_value));
            sections.push(MetadataSection {
                title: "EXIF".to_string(),
                fields,
            });
        }

        if let Some(xmp) = &self.xmp
            && !xmp.is_empty()
        {
            let mut fields = Vec::new();
            if let Some(title) = &xmp.title {
                fields.push(field("Title", &with_source(title, xmp.sources.title)));
            }
            if let Some(description) = &xmp.description {
                fields.push(field(
                    "Description",
                    &with_source(description, xmp.sources.description),
                ));
            }
            if let Some(creator) = &xmp.creator {
                fields.push(field("Author", &with_source(creator, xmp.sources.creator)));
            }
            if !xmp.tags.is_empty() {
                fields.push(field(
                    "Tags",
                    &with_source(&xmp.tags.join(", "), xmp.sources.tags),
                ));
            }
            if let Some(rating) = &xmp.rating {
                let display = if rating.chars().all(|c| c.is_ascii_digit()) {
                    format!("{rating} / 5")
                } else {
                    rating.clone()
                };
                fields.push(field(
                    "Rating",
                    &with_source(&display, xmp.sources.rating),
                ));
            }
            sections.push(MetadataSection {
                title: "XMP".to_string(),
                fields,
            });
        }

        if let Some(iptc) = &self.iptc
            && !iptc.is_empty()
        {
            let mut fields = Vec::new();
            if let Some(title) = &iptc.title {
                fields.push(field("Title", title));
            }
            if let Some(description) = &iptc.description {
                fields.push(field("Description", description));
            }
            if let Some(author) = &iptc.author {
                fields.push(field("Author", author));
            }
            if !iptc.keywords.is_empty() {
                fields.push(field("Keywords", &iptc.keywords.join(", ")));
            }
            if let Some(copyright) = &iptc.copyright {
                fields.push(field("Copyright", copyright));
            }
            if let Some(city) = &iptc.city {
                fields.push(field("City", city));
            }
            if let Some(country) = &iptc.country {
                fields.push(field("Country", country));
            }
            sections.push(MetadataSection {
                title: "IPTC".to_string(),
                fields,
            });
        }

        if !self.warnings.is_empty() {
            sections.push(MetadataSection {
                title: "Warnings".to_string(),
                fields: self
                    .warnings
                    .iter()
                    .map(|warning| field("Warning", warning))
                    .collect(),
            });
        }

        sections
    }

    /// Plain-text rendition of all metadata for clipboard copy.
    pub fn to_copy_text(&self, reveal_gps: bool) -> String {
        let mut lines = Vec::new();
        for (index, section) in self.sections(reveal_gps).into_iter().enumerate() {
            if index > 0 {
                lines.push(String::new());
            }
            lines.push(format!("[{}]", section.title));
            for field in section.fields {
                lines.push(format!("{}: {}", field.label, field.value));
            }
        }
        lines.join("\n")
    }
}

fn field(label: &str, value: &str) -> MetadataField {
    MetadataField {
        label: label.to_string(),
        value: value.to_string(),
    }
}

fn with_source(value: &str, source: Option<MetadataSource>) -> String {
    match source {
        Some(source) => format!("{value} [{}]", source.label()),
        None => value.to_string(),
    }
}

/// Read metadata from `path` (read-only). Intended to run on a worker thread.
pub fn read_metadata(path: &Path) -> Result<FileMetadata, MetadataError> {
    let metadata = fs::metadata(path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            MetadataError::NotFound(path.to_path_buf())
        } else {
            MetadataError::Io {
                path: path.to_path_buf(),
                source,
            }
        }
    })?;
    let file_size = metadata.len();
    let modified = metadata.modified().ok();
    let mut warnings = Vec::new();
    let data = read_file_limited(path, &mut warnings)?;
    Ok(parse_metadata_inner(
        path,
        &data,
        file_size,
        modified,
        &mut warnings,
    ))
}

/// Parse metadata from an in-memory buffer. Useful for tests and for callers
/// that already read the file bytes on a worker thread.
pub fn parse_metadata(
    path: &Path,
    data: &[u8],
    file_size: u64,
    modified: Option<SystemTime>,
) -> FileMetadata {
    let mut warnings = Vec::new();
    parse_metadata_inner(path, data, file_size, modified, &mut warnings)
}

fn read_file_limited(path: &Path, warnings: &mut Vec<String>) -> Result<Vec<u8>, MetadataError> {
    let file = fs::File::open(path).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            MetadataError::NotFound(path.to_path_buf())
        } else {
            MetadataError::Io {
                path: path.to_path_buf(),
                source,
            }
        }
    })?;
    let mut data = Vec::new();
    file.take(MAX_METADATA_FILE_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|source| MetadataError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if data.len() > MAX_METADATA_FILE_BYTES {
        data.truncate(MAX_METADATA_FILE_BYTES);
        warnings.push(format!(
            "File is larger than {} MiB; metadata scan was limited to the file prefix",
            MAX_METADATA_FILE_BYTES / (1024 * 1024)
        ));
    }
    Ok(data)
}

fn parse_metadata_inner(
    path: &Path,
    data: &[u8],
    file_size: u64,
    modified: Option<SystemTime>,
    warnings: &mut Vec<String>,
) -> FileMetadata {
    let format = detect_format(path, data);
    let mut basic = FileBasicInfo {
        format: format_label(path, format),
        dimension_unit: "px".to_string(),
        size_bytes: file_size,
        modified_utc: modified.map(format_system_time_utc),
        ..FileBasicInfo::default()
    };

    let mut svg_xmp = None;
    match format {
        Format::Jpeg | Format::Png | Format::WebP => {
            if let Ok(size) = imagesize::blob_size(data) {
                basic.width = u32::try_from(size.width).ok();
                basic.height = u32::try_from(size.height).ok();
            }
        }
        Format::Svg | Format::Svgz => {
            if let Some(text) = decode_svg_text(data, format, warnings) {
                parse_svg_metadata(&text, &mut basic, &mut svg_xmp, warnings);
            }
        }
        Format::Pdf => {
            basic.dimension_unit = "pt".to_string();
            if let Some((width, height)) = find_pdf_mediabox(data) {
                basic.width = Some(width);
                basic.height = Some(height);
            }
            basic.pages = pdf_page_count(data);
        }
        Format::Other => {}
    }

    let mut blocks = ExtractedBlocks::default();
    match format {
        Format::Jpeg => scan_jpeg(data, &mut blocks, warnings),
        Format::Png => scan_png(data, &mut blocks, warnings),
        Format::WebP => scan_webp(data, &mut blocks, warnings),
        Format::Pdf => scan_pdf(data, &mut blocks, warnings),
        Format::Svg | Format::Svgz | Format::Other => {}
    }

    let mut exif = None;
    if let Some(raw) = blocks.exif.as_deref() {
        exif = parse_exif(raw, warnings);
    }

    let mut iptc = None;
    if let Some(raw) = blocks.iptc.as_deref() {
        match parse_iptc(raw) {
            Ok(Some(info)) => iptc = Some(info),
            Ok(None) => {}
            Err(error) => warnings.push(format!("IPTC skipped: {error}")),
        }
    }

    let mut embedded_xmp = svg_xmp;
    if let Some(info) = embedded_xmp.as_mut() {
        assign_xmp_sources(info, MetadataSource::Embedded);
    }
    if let Some(raw) = blocks.xmp.as_deref() {
        apply_xmp(
            raw,
            "XMP",
            MetadataSource::Embedded,
            &mut embedded_xmp,
            warnings,
        );
    }
    // A valid sidecar XMP overrides embedded XMP for display. When a field in
    // both places has the same value (e.g. after /meta writeback), it is
    // labelled as embedded since the original file now carries it too.
    let mut sidecar_xmp = None;
    if let Some(sidecar) = read_sidecar_xmp(path, warnings) {
        match parse_xmp_bytes(&sidecar) {
            Ok(Some(mut info)) => {
                assign_xmp_sources(&mut info, MetadataSource::Sidecar);
                reconcile_sidecar_sources(&mut info, embedded_xmp.as_ref());
                sidecar_xmp = Some(info);
            }
            Ok(None) => warnings.push(format!(
                "XMP sidecar skipped: empty packet ('{}')",
                sidecar_path_for(path).display()
            )),
            Err(error) => warnings.push(format!(
                "XMP sidecar skipped: malformed XML ({error})"
            )),
        }
    }
    let xmp = match sidecar_xmp {
        Some(info) => (!info.is_empty()).then_some(info),
        None => embedded_xmp,
    };

    let mut metadata = FileMetadata {
        file_name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        basic,
        exif,
        xmp,
        iptc,
        warnings: std::mem::take(warnings),
    };
    enforce_text_limits(&mut metadata);
    metadata
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Jpeg,
    Png,
    WebP,
    Svg,
    Svgz,
    Pdf,
    Other,
}

fn detect_format(path: &Path, data: &[u8]) -> Format {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Format::Png;
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Format::Jpeg;
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Format::WebP;
    }
    if data.len() >= 1024 {
        if data[..1024].windows(5).any(|window| window == b"%PDF-") {
            return Format::Pdf;
        }
    } else if data.windows(5).any(|window| window == b"%PDF-") {
        return Format::Pdf;
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase());
    if data.starts_with(&[0x1F, 0x8B]) && extension.as_deref() == Some("svgz") {
        return Format::Svgz;
    }
    if extension.as_deref() == Some("svgz") {
        return Format::Svgz;
    }
    if extension.as_deref() == Some("svg") || looks_like_svg(data) {
        return Format::Svg;
    }
    Format::Other
}

fn looks_like_svg(data: &[u8]) -> bool {
    let prefix = String::from_utf8_lossy(&data[..data.len().min(4096)]);
    prefix.to_ascii_lowercase().contains("<svg")
}

fn format_label(path: &Path, format: Format) -> String {
    match format {
        Format::Jpeg => "JPEG".to_string(),
        Format::Png => "PNG".to_string(),
        Format::WebP => "WebP".to_string(),
        Format::Svg => "SVG".to_string(),
        Format::Svgz => "SVGZ".to_string(),
        Format::Pdf => "PDF".to_string(),
        Format::Other => path
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| !extension.is_empty())
            .map(|extension| extension.to_ascii_uppercase())
            .unwrap_or_else(|| "Unknown".to_string()),
    }
}

#[derive(Default)]
struct ExtractedBlocks {
    exif: Option<Vec<u8>>,
    xmp: Option<Vec<u8>>,
    iptc: Option<Vec<u8>>,
}

fn accept_block(kind: &str, bytes: &[u8], warnings: &mut Vec<String>) -> Option<Vec<u8>> {
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() > MAX_METADATA_BLOCK_BYTES {
        warnings.push(format!(
            "Skipped oversized {kind} block ({} bytes; limit {} bytes)",
            bytes.len(),
            MAX_METADATA_BLOCK_BYTES
        ));
        return None;
    }
    Some(bytes.to_vec())
}

fn strip_exif_prefix(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(EXIF_PREFIX).unwrap_or(bytes)
}

fn scan_jpeg(data: &[u8], blocks: &mut ExtractedBlocks, warnings: &mut Vec<String>) {
    let mut offset = 2usize;
    while offset + 1 < data.len() {
        if data[offset] != 0xFF {
            // Resynchronise on the next marker byte after unexpected padding.
            offset += 1;
            continue;
        }
        while offset < data.len() && data[offset] == 0xFF {
            offset += 1;
        }
        if offset >= data.len() {
            break;
        }
        let marker = data[offset];
        offset += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if offset + 2 > data.len() {
            warnings.push("JPEG metadata scan stopped: truncated segment header".to_string());
            break;
        }
        let length = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
        offset += 2;
        if length < 2 || offset.saturating_add(length - 2) > data.len() {
            warnings.push(
                "JPEG metadata scan stopped: truncated or invalid segment length".to_string(),
            );
            break;
        }
        let content = &data[offset..offset + length - 2];
        offset += length - 2;

        match marker {
            0xE1 => {
                if let Some(exif_payload) = content.strip_prefix(EXIF_PREFIX) {
                    if blocks.exif.is_none() {
                        blocks.exif = accept_block("EXIF", exif_payload, warnings);
                    }
                } else if let Some(xmp_payload) = content.strip_prefix(XMP_JPEG_PREFIX)
                    && blocks.xmp.is_none()
                {
                    blocks.xmp = accept_block("XMP", xmp_payload, warnings);
                }
            }
            0xED if blocks.iptc.is_none() => {
                blocks.iptc = extract_photoshop_iptc(content, warnings);
            }
            _ => {}
        }
    }
}

fn extract_photoshop_iptc(content: &[u8], warnings: &mut Vec<String>) -> Option<Vec<u8>> {
    let rest = content.strip_prefix(PHOTOSHOP_PREFIX)?;
    let mut offset = 0usize;
    while offset + 12 <= rest.len() {
        if &rest[offset..offset + 4] != b"8BIM" {
            warnings.push("IPTC skipped: malformed Photoshop IRB signature".to_string());
            return None;
        }
        let resource_id = u16::from_be_bytes([rest[offset + 4], rest[offset + 5]]);
        let mut cursor = offset + 6;
        let name_length = rest[cursor] as usize;
        cursor += 1;
        let name_end = match cursor.checked_add(name_length) {
            Some(end) if end <= rest.len() => end,
            _ => {
                warnings.push("IPTC skipped: truncated Photoshop IRB name".to_string());
                return None;
            }
        };
        cursor = name_end;
        // Pascal string (length byte + characters) is padded to an even size.
        if (1 + name_length) % 2 == 1 {
            cursor += 1;
        }
        if cursor + 4 > rest.len() {
            warnings.push("IPTC skipped: truncated Photoshop IRB resource size".to_string());
            return None;
        }
        let size = u32::from_be_bytes([
            rest[cursor],
            rest[cursor + 1],
            rest[cursor + 2],
            rest[cursor + 3],
        ]) as usize;
        cursor += 4;
        let data_end = match cursor.checked_add(size) {
            Some(end) if end <= rest.len() => end,
            _ => {
                warnings.push("IPTC skipped: truncated Photoshop IRB resource data".to_string());
                return None;
            }
        };
        let resource = &rest[cursor..data_end];
        if resource_id == IPTC_RESOURCE_ID {
            return accept_block("IPTC", resource, warnings);
        }
        cursor = data_end + (size % 2);
        offset = cursor;
    }
    None
}

fn scan_png(data: &[u8], blocks: &mut ExtractedBlocks, warnings: &mut Vec<String>) {
    if data.len() < 8 {
        return;
    }
    let mut offset = 8usize;
    while offset + 12 <= data.len() {
        let length = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        let kind = &data[offset + 4..offset + 8];
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(length) else {
            warnings.push("PNG metadata scan stopped: invalid chunk length".to_string());
            break;
        };
        let Some(chunk_end) = data_end.checked_add(4) else {
            warnings.push("PNG metadata scan stopped: invalid chunk length".to_string());
            break;
        };
        if chunk_end > data.len() {
            warnings.push("PNG metadata scan stopped: truncated chunk".to_string());
            break;
        }
        let content = &data[data_start..data_end];
        match kind {
            b"eXIf" => {
                if blocks.exif.is_none() {
                    blocks.exif = accept_block("EXIF", strip_exif_prefix(content), warnings);
                }
            }
            b"iTXt" => {
                if blocks.xmp.is_none()
                    && let Some(xmp) = parse_png_itxt_xmp(content, warnings)
                {
                    blocks.xmp = Some(xmp);
                }
            }
            b"tEXt" => {
                if blocks.xmp.is_none()
                    && let Some(nul) = content.iter().position(|&byte| byte == 0)
                    && &content[..nul] == XMP_PNG_KEYWORD
                {
                    blocks.xmp = accept_block("XMP", &content[nul + 1..], warnings);
                }
            }
            b"zTXt" => {
                if blocks.xmp.is_none()
                    && let Some(xmp) = parse_png_ztxt_xmp(content, warnings)
                {
                    blocks.xmp = Some(xmp);
                }
            }
            b"IEND" => break,
            _ => {}
        }
        offset = chunk_end;
    }
}

fn parse_png_itxt_xmp(content: &[u8], warnings: &mut Vec<String>) -> Option<Vec<u8>> {
    let keyword_end = content.iter().position(|&byte| byte == 0)?;
    if &content[..keyword_end] != XMP_PNG_KEYWORD {
        return None;
    }
    let mut cursor = keyword_end + 1;
    if cursor + 2 > content.len() {
        warnings.push("PNG XMP skipped: truncated iTXt chunk".to_string());
        return None;
    }
    let compression_flag = content[cursor];
    let compression_method = content[cursor + 1];
    cursor += 2;
    let language_end = content[cursor..].iter().position(|&byte| byte == 0)? + cursor;
    cursor = language_end + 1;
    let translated_end = content[cursor..].iter().position(|&byte| byte == 0)? + cursor;
    cursor = translated_end + 1;
    let text = &content[cursor..];

    match compression_flag {
        0 => accept_block("XMP", text, warnings),
        1 => {
            if compression_method != 0 {
                warnings
                    .push("PNG XMP skipped: unsupported iTXt compression method".to_string());
                return None;
            }
            decompress_bounded(text, false, "XMP", warnings)
        }
        _ => {
            warnings.push("PNG XMP skipped: invalid iTXt compression flag".to_string());
            None
        }
    }
}

fn parse_png_ztxt_xmp(content: &[u8], warnings: &mut Vec<String>) -> Option<Vec<u8>> {
    let keyword_end = content.iter().position(|&byte| byte == 0)?;
    if &content[..keyword_end] != XMP_PNG_KEYWORD {
        return None;
    }
    let cursor = keyword_end + 1;
    if cursor + 1 > content.len() {
        warnings.push("PNG XMP skipped: truncated zTXt chunk".to_string());
        return None;
    }
    if content[cursor] != 0 {
        warnings.push("PNG XMP skipped: unsupported zTXt compression method".to_string());
        return None;
    }
    decompress_bounded(&content[cursor + 1..], false, "XMP", warnings)
}

fn scan_webp(data: &[u8], blocks: &mut ExtractedBlocks, warnings: &mut Vec<String>) {
    if data.len() < 12 {
        return;
    }
    let mut offset = 12usize;
    while offset + 8 <= data.len() {
        let id = &data[offset..offset + 4];
        let size = u32::from_le_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let Some(data_end) = data_start.checked_add(size) else {
            warnings.push("WebP metadata scan stopped: invalid chunk length".to_string());
            break;
        };
        if data_end > data.len() {
            warnings.push("WebP metadata scan stopped: truncated chunk".to_string());
            break;
        }
        let content = &data[data_start..data_end];
        match id {
            b"EXIF" => {
                if blocks.exif.is_none() {
                    blocks.exif = accept_block("EXIF", strip_exif_prefix(content), warnings);
                }
            }
            b"XMP " if blocks.xmp.is_none() => {
                blocks.xmp = accept_block("XMP", content, warnings);
            }
            _ => {}
        }
        offset = data_end.saturating_add(size & 1);
    }
}

fn scan_pdf(data: &[u8], blocks: &mut ExtractedBlocks, warnings: &mut Vec<String>) {
    for (open, close) in [
        (&b"<x:xmpmeta"[..], &b"</x:xmpmeta>"[..]),
        (&b"<rdf:RDF"[..], &b"</rdf:RDF>"[..]),
    ] {
        if let Some(start) = find_subslice(data, open)
            && let Some(relative_end) = find_subslice(&data[start..], close)
        {
            let end = start + relative_end + close.len();
            blocks.xmp = accept_block("XMP", &data[start..end], warnings);
            return;
        }
    }
}

fn decode_svg_text(data: &[u8], format: Format, warnings: &mut Vec<String>) -> Option<String> {
    let bytes = if format == Format::Svgz {
        decompress_bounded(data, true, "SVGZ metadata", warnings)?
    } else {
        data.to_vec()
    };
    let text = String::from_utf8_lossy(&bytes);
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

fn decompress_bounded(
    bytes: &[u8],
    gzip: bool,
    kind: &str,
    warnings: &mut Vec<String>,
) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    let result = if gzip {
        flate2::read::GzDecoder::new(bytes)
            .take(MAX_METADATA_BLOCK_BYTES as u64 + 1)
            .read_to_end(&mut output)
    } else {
        flate2::read::ZlibDecoder::new(bytes)
            .take(MAX_METADATA_BLOCK_BYTES as u64 + 1)
            .read_to_end(&mut output)
    };
    match result {
        Ok(_) if output.len() > MAX_METADATA_BLOCK_BYTES => {
            warnings.push(format!(
                "Skipped oversized {kind} block (decompressed larger than {} bytes)",
                MAX_METADATA_BLOCK_BYTES
            ));
            None
        }
        Ok(_) => Some(output),
        Err(error) => {
            warnings.push(format!("{kind} skipped: decompression failed ({error})"));
            None
        }
    }
}

fn parse_exif(raw: &[u8], warnings: &mut Vec<String>) -> Option<ExifInfo> {
    let mut reader = exif::Reader::new();
    reader.continue_on_error(true);
    let parsed = match reader.read_raw(strip_exif_prefix(raw).to_vec()) {
        Ok(exif) => exif,
        Err(error) => match error.distill_partial_result(|errors| {
            if !errors.is_empty() {
                warnings.push(format!(
                    "EXIF partially corrupted: {} field(s) skipped",
                    errors.len()
                ));
            }
        }) {
            Ok(exif) => exif,
            Err(error) => {
                warnings.push(format!("EXIF skipped: {error}"));
                return None;
            }
        },
    };
    let info = build_exif_info(&parsed);
    (!info.is_empty()).then_some(info)
}

fn build_exif_info(exif: &exif::Exif) -> ExifInfo {
    let make = exif_text(exif, Tag::Make);
    let model = exif_text(exif, Tag::Model);
    let lens_model = exif_text(exif, Tag::LensModel);
    let aperture = exif_number(exif, Tag::FNumber)
        .or_else(|| {
            exif_number(exif, Tag::ApertureValue).map(|apex| 2.0_f64.powf(apex / 2.0))
        })
        .and_then(|value| (value.is_finite() && value > 0.0).then(|| format!("f/{value:.1}")));
    let shutter = exif_number(exif, Tag::ExposureTime)
        .or_else(|| {
            exif_number(exif, Tag::ShutterSpeedValue).map(|apex| 2.0_f64.powf(-apex))
        })
        .and_then(format_shutter_seconds);
    let iso = exif
        .get_field(Tag::PhotographicSensitivity, In::PRIMARY)
        .or_else(|| exif.get_field(Tag::ISOSpeed, In::PRIMARY))
        .and_then(|field| field.value.get_uint(0))
        .map(|value| format!("ISO {value}"));
    let mut focal_length = exif_rational(exif, Tag::FocalLength).and_then(|rational| {
        let value = rational.to_f64();
        (value.is_finite() && value > 0.0).then(|| format!("{} mm", format_number(value, 2)))
    });
    if let Some(equivalent) = exif
        .get_field(Tag::FocalLengthIn35mmFilm, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .filter(|&value| value > 0)
    {
        match focal_length.as_mut() {
            Some(text) => text.push_str(&format!(" (35mm equiv: {equivalent} mm)")),
            None => focal_length = Some(format!("{equivalent} mm (35mm equivalent)")),
        }
    }
    let taken_at = exif_text(exif, Tag::DateTimeOriginal)
        .or_else(|| exif_text(exif, Tag::DateTimeDigitized))
        .or_else(|| exif_text(exif, Tag::DateTime));
    let software = exif_text(exif, Tag::Software);
    let gps = parse_gps(exif);

    ExifInfo {
        make,
        model,
        lens_model,
        aperture,
        shutter,
        iso,
        focal_length,
        taken_at,
        software,
        gps,
    }
}

fn format_shutter_seconds(seconds: f64) -> Option<String> {
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    if seconds >= 1.0 {
        Some(format!("{} s", format_number(seconds, 2)))
    } else {
        let denominator = (1.0 / seconds).round() as u64;
        Some(format!("1/{denominator} s"))
    }
}

fn exif_text(exif: &exif::Exif, tag: Tag) -> Option<String> {
    let field = exif.get_field(tag, In::PRIMARY)?;
    let text = match &field.value {
        Value::Ascii(parts) => parts
            .iter()
            .map(|part| {
                let bytes: Vec<u8> = part
                    .iter()
                    .copied()
                    .take_while(|&byte| byte != 0)
                    .collect();
                String::from_utf8_lossy(&bytes).into_owned()
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => field.display_value().to_string(),
    };
    let text = sanitize_text(&text);
    (!text.is_empty()).then_some(text)
}

fn exif_rational(exif: &exif::Exif, tag: Tag) -> Option<exif::Rational> {
    match &exif.get_field(tag, In::PRIMARY)?.value {
        Value::Rational(values) => values.first().copied(),
        _ => None,
    }
}

fn exif_number(exif: &exif::Exif, tag: Tag) -> Option<f64> {
    match &exif.get_field(tag, In::PRIMARY)?.value {
        Value::Rational(values) => values.first().map(exif::Rational::to_f64),
        Value::SRational(values) => values.first().map(exif::SRational::to_f64),
        _ => None,
    }
}

fn parse_gps(exif: &exif::Exif) -> Option<GpsInfo> {
    let info = GpsInfo {
        latitude: gps_coordinate(exif, Tag::GPSLatitude, Tag::GPSLatitudeRef, "S"),
        longitude: gps_coordinate(exif, Tag::GPSLongitude, Tag::GPSLongitudeRef, "W"),
        altitude: gps_altitude(exif),
    };
    (!info.is_empty()).then_some(info)
}

fn gps_coordinate(
    exif: &exif::Exif,
    value_tag: Tag,
    reference_tag: Tag,
    negative_reference: &str,
) -> Option<f64> {
    let values = match &exif.get_field(value_tag, In::PRIMARY)?.value {
        Value::Rational(values) if values.len() >= 3 => values,
        _ => return None,
    };
    let mut coordinate = values[0].to_f64()
        + values[1].to_f64() / 60.0
        + values[2].to_f64() / 3600.0;
    if !coordinate.is_finite() {
        return None;
    }
    if let Some(reference) = exif_text(exif, reference_tag)
        && reference.eq_ignore_ascii_case(negative_reference)
    {
        coordinate = -coordinate;
    }
    Some(coordinate)
}

fn gps_altitude(exif: &exif::Exif) -> Option<f64> {
    let mut altitude = exif_rational(exif, Tag::GPSAltitude)?.to_f64();
    if !altitude.is_finite() {
        return None;
    }
    if exif
        .get_field(Tag::GPSAltitudeRef, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        == Some(1)
    {
        altitude = -altitude;
    }
    Some(altitude)
}

fn parse_iptc(raw: &[u8]) -> Result<Option<IptcInfo>, String> {
    let utf8 = raw
        .windows(3)
        .any(|window| window == b"\x1b%G");
    let mut info = IptcInfo::default();
    let mut offset = 0usize;
    while offset < raw.len() {
        if offset + 5 > raw.len() {
            return Err("truncated IPTC dataset header".to_string());
        }
        if raw[offset] != 0x1C {
            return Err("malformed IPTC dataset marker".to_string());
        }
        let record = raw[offset + 1];
        let dataset = raw[offset + 2];
        let short_length = u16::from_be_bytes([raw[offset + 3], raw[offset + 4]]) as usize;
        let mut cursor = offset + 5;
        let length = if short_length & 0x8000 != 0 {
            let length_bytes = short_length & 0x7FFF;
            if length_bytes == 0 || length_bytes > 4 || cursor + length_bytes > raw.len() {
                return Err("malformed IPTC extended length".to_string());
            }
            let mut extended = 0usize;
            for &byte in &raw[cursor..cursor + length_bytes] {
                extended = extended
                    .checked_shl(8)
                    .and_then(|value| value.checked_add(usize::from(byte)))
                    .ok_or_else(|| "IPTC extended length overflow".to_string())?;
            }
            cursor += length_bytes;
            extended
        } else {
            short_length
        };
        let Some(end) = cursor.checked_add(length) else {
            return Err("IPTC dataset length overflow".to_string());
        };
        if end > raw.len() {
            return Err("truncated IPTC dataset".to_string());
        }
        let value = decode_iptc_text(&raw[cursor..end], utf8);
        offset = end;
        if record != 2 || value.is_empty() {
            continue;
        }
        match dataset {
            5 => set_if_empty(&mut info.title, value),
            25 => info.keywords.push(value),
            80 => set_if_empty(&mut info.author, value),
            85 => {}
            90 => set_if_empty(&mut info.city, value),
            101 => set_if_empty(&mut info.country, value),
            116 => set_if_empty(&mut info.copyright, value),
            120 => set_if_empty(&mut info.description, value),
            _ => {}
        }
    }
    Ok((!info.is_empty()).then_some(info))
}

fn decode_iptc_text(bytes: &[u8], utf8: bool) -> String {
    let decoded = if utf8 {
        String::from_utf8_lossy(bytes).into_owned()
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        text.to_string()
    } else {
        bytes.iter().map(|&byte| char::from(byte)).collect()
    };
    sanitize_text(&decoded)
}

fn set_if_empty(target: &mut Option<String>, value: String) {
    if target.is_none() {
        *target = Some(value);
    }
}

pub(crate) fn parse_xmp_bytes(bytes: &[u8]) -> Result<Option<XmpInfo>, String> {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text
        .trim_matches(|character: char| {
            character == '\u{feff}' || character == '\0' || character.is_whitespace()
        });
    if trimmed.is_empty() {
        return Ok(None);
    }
    parse_xmp_text(trimmed).map(Some)
}

fn parse_xmp_text(text: &str) -> Result<XmpInfo, String> {
    let document = Document::parse(text).map_err(|error| error.to_string())?;
    let mut info = XmpInfo::default();
    for node in document.descendants().filter(Node::is_element) {
        let name = node.tag_name().name();
        match name {
            "title" => {
                if info.title.is_none() {
                    info.title = extract_alt(node);
                }
            }
            "description" => {
                if info.description.is_none() {
                    info.description = extract_alt(node);
                }
            }
            "creator" => {
                if info.creator.is_none() {
                    let values = extract_list(node);
                    if !values.is_empty() {
                        info.creator = Some(values.join(", "));
                    }
                }
            }
            "subject" => {
                for tag in extract_list(node) {
                    if !info.tags.contains(&tag) {
                        info.tags.push(tag);
                    }
                }
            }
            "Rating" => {
                if info.rating.is_none() {
                    let rating = sanitize_text(&collect_text(node));
                    if !rating.is_empty() {
                        info.rating = Some(rating);
                    }
                }
            }
            "Description" => {
                for attribute in node.attributes() {
                    match attribute.name() {
                        "title" => {
                            if info.title.is_none() {
                                let value = sanitize_text(attribute.value());
                                if !value.is_empty() {
                                    info.title = Some(value);
                                }
                            }
                        }
                        "description" => {
                            if info.description.is_none() {
                                let value = sanitize_text(attribute.value());
                                if !value.is_empty() {
                                    info.description = Some(value);
                                }
                            }
                        }
                        "creator" => {
                            if info.creator.is_none() {
                                let value = sanitize_text(attribute.value());
                                if !value.is_empty() {
                                    info.creator = Some(value);
                                }
                            }
                        }
                        "subject" => {
                            let value = sanitize_text(attribute.value());
                            if !value.is_empty() && !info.tags.contains(&value) {
                                info.tags.push(value);
                            }
                        }
                        "Rating" if info.rating.is_none() => {
                            let value = sanitize_text(attribute.value());
                            if !value.is_empty() {
                                info.rating = Some(value);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Ok(info)
}

fn extract_alt(node: Node<'_, '_>) -> Option<String> {
    let mut items: Vec<Node<'_, '_>> = node
        .descendants()
        .filter(|descendant| {
            descendant.is_element() && descendant.tag_name().name() == "li"
        })
        .collect();
    if items.is_empty() {
        let text = sanitize_text(&collect_text(node));
        return (!text.is_empty()).then_some(text);
    }
    if let Some(position) = items.iter().position(|item| {
        item.attributes()
            .any(|attribute| attribute.name() == "lang" && attribute.value() == "x-default")
    }) {
        items.rotate_left(position);
    }
    for item in items {
        let text = sanitize_text(&collect_text(item));
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

fn extract_list(node: Node<'_, '_>) -> Vec<String> {
    let mut values = Vec::new();
    for item in node
        .descendants()
        .filter(|descendant| descendant.is_element() && descendant.tag_name().name() == "li")
    {
        let text = sanitize_text(&collect_text(item));
        if !text.is_empty() && !values.contains(&text) {
            values.push(text);
        }
    }
    if values.is_empty() {
        let text = sanitize_text(&collect_text(node));
        if !text.is_empty() {
            values.push(text);
        }
    }
    values
}

fn collect_text(node: Node<'_, '_>) -> String {
    let mut text = String::new();
    for descendant in node.descendants() {
        if descendant.is_text()
            && let Some(part) = descendant.text()
        {
            text.push_str(part);
        }
    }
    text
}

fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|&character| character != '\0' && character != '\r')
        .map(|character| {
            if character == '\t' || (character.is_control() && character != '\n') {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Extract raw embedded XMP payload bytes from a file buffer (no sidecar).
pub(crate) fn extract_embedded_xmp_xml(path: &Path, data: &[u8]) -> Option<Vec<u8>> {
    let format = detect_format(path, data);
    let mut blocks = ExtractedBlocks::default();
    let mut warnings = Vec::new();
    match format {
        Format::Jpeg => scan_jpeg(data, &mut blocks, &mut warnings),
        Format::Png => scan_png(data, &mut blocks, &mut warnings),
        Format::WebP => scan_webp(data, &mut blocks, &mut warnings),
        Format::Pdf => scan_pdf(data, &mut blocks, &mut warnings),
        Format::Svg | Format::Svgz | Format::Other => {}
    }
    blocks.xmp
}

/// Parse embedded XMP only (ignoring any sidecar), used for writeback
/// validation after rewriting a temporary image file.
pub(crate) fn extract_embedded_xmp_info(path: &Path, data: &[u8]) -> Option<XmpInfo> {
    let xml = extract_embedded_xmp_xml(path, data)?;
    let mut info = parse_xmp_bytes(&xml).ok()??;
    assign_xmp_sources(&mut info, MetadataSource::Embedded);
    (!info.is_empty()).then_some(info)
}

fn reconcile_sidecar_sources(sidecar: &mut XmpInfo, embedded: Option<&XmpInfo>) {
    let Some(embedded) = embedded else {
        return;
    };
    if sidecar
        .title
        .as_ref()
        .is_some_and(|value| embedded.title.as_ref() == Some(value))
    {
        sidecar.sources.title = Some(MetadataSource::Embedded);
    }
    if sidecar
        .description
        .as_ref()
        .is_some_and(|value| embedded.description.as_ref() == Some(value))
    {
        sidecar.sources.description = Some(MetadataSource::Embedded);
    }
    if sidecar
        .creator
        .as_ref()
        .is_some_and(|value| embedded.creator.as_ref() == Some(value))
    {
        sidecar.sources.creator = Some(MetadataSource::Embedded);
    }
    if !sidecar.tags.is_empty() && embedded.tags == sidecar.tags {
        sidecar.sources.tags = Some(MetadataSource::Embedded);
    }
    if let (Some(sidecar_rating), Some(embedded_rating)) =
        (sidecar.rating.as_deref(), embedded.rating.as_deref())
    {
        let sidecar_value = sidecar_rating.trim().parse::<i32>();
        let embedded_value = embedded_rating.trim().parse::<i32>();
        if sidecar_rating.trim() == embedded_rating.trim()
            || (sidecar_value.is_ok() && sidecar_value == embedded_value)
        {
            sidecar.sources.rating = Some(MetadataSource::Embedded);
        }
    }
}

fn assign_xmp_sources(info: &mut XmpInfo, source: MetadataSource) {
    if info.title.is_some() {
        info.sources.title = Some(source);
    }
    if info.description.is_some() {
        info.sources.description = Some(source);
    }
    if info.creator.is_some() {
        info.sources.creator = Some(source);
    }
    if !info.tags.is_empty() {
        info.sources.tags = Some(source);
    }
    if info.rating.is_some() {
        info.sources.rating = Some(source);
    }
}

fn apply_xmp(
    bytes: &[u8],
    source: &str,
    origin: MetadataSource,
    target: &mut Option<XmpInfo>,
    warnings: &mut Vec<String>,
) {
    match parse_xmp_bytes(bytes) {
        Ok(Some(mut info)) if !info.is_empty() => {
            assign_xmp_sources(&mut info, origin);
            match target {
                Some(existing) => existing.merge_missing(&info),
                None => *target = Some(info),
            }
        }
        Ok(_) => {}
        Err(error) => warnings.push(format!("{source} skipped: malformed XML ({error})")),
    }
}

fn parse_svg_metadata(
    text: &str,
    basic: &mut FileBasicInfo,
    svg_xmp: &mut Option<XmpInfo>,
    warnings: &mut Vec<String>,
) {
    let document = match Document::parse(text) {
        Ok(document) => document,
        Err(error) => {
            warnings.push(format!("SVG metadata skipped: malformed XML ({error})"));
            return;
        }
    };
    let root = document.root_element();
    let width = root.attribute("width").and_then(parse_svg_length);
    let height = root.attribute("height").and_then(parse_svg_length);
    if let (Some(width), Some(height)) = (width, height) {
        basic.width = Some(width);
        basic.height = Some(height);
    } else if let Some(view_box) = root
        .attribute("viewBox")
        .or_else(|| root.attribute("viewbox"))
    {
        let values: Vec<f64> = view_box
            .split(|character: char| character == ',' || character.is_whitespace())
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse().ok())
            .collect();
        if values.len() >= 4 && values[2] > 0.0 && values[3] > 0.0 {
            basic.width = Some(values[2].round() as u32);
            basic.height = Some(values[3].round() as u32);
        }
    }

    let mut title = None;
    let mut description = None;
    for child in root.children().filter(Node::is_element) {
        match child.tag_name().name() {
            "title" => {
                if title.is_none() {
                    let value = sanitize_text(&collect_text(child));
                    if !value.is_empty() {
                        title = Some(value);
                    }
                }
            }
            "desc" => {
                if description.is_none() {
                    let value = sanitize_text(&collect_text(child));
                    if !value.is_empty() {
                        description = Some(value);
                    }
                }
            }
            "metadata" => {
                let range = child.range();
                if let Some(snippet) = text.get(range) {
                    match parse_xmp_text(snippet) {
                        Ok(info) if !info.is_empty() => match svg_xmp.as_mut() {
                            Some(existing) => existing.merge_missing(&info),
                            None => *svg_xmp = Some(info),
                        },
                        Ok(_) => {}
                        Err(error) => warnings.push(format!(
                            "SVG XMP metadata skipped: malformed XML ({error})"
                        )),
                    }
                }
            }
            _ => {}
        }
    }

    if title.is_some() || description.is_some() {
        let fallback = XmpInfo {
            title,
            description,
            ..XmpInfo::default()
        };
        match svg_xmp.as_mut() {
            Some(existing) => existing.merge_missing(&fallback),
            None => *svg_xmp = Some(fallback),
        }
    }
}

fn parse_svg_length(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let numeric = trimmed
        .strip_suffix("px")
        .or_else(|| trimmed.strip_suffix("PX"))
        .unwrap_or(trimmed);
    let value: f64 = numeric.trim().parse().ok()?;
    if value.is_finite() && value > 0.0 {
        Some(value.round() as u32)
    } else {
        None
    }
}

fn find_pdf_mediabox(data: &[u8]) -> Option<(u32, u32)> {
    let position = find_subslice(data, b"/MediaBox")?;
    let rest = &data[position + b"/MediaBox".len()..];
    let open = rest.iter().position(|&byte| byte == b'[')?;
    let close = rest[open + 1..].iter().position(|&byte| byte == b']')?;
    let text = std::str::from_utf8(&rest[open + 1..open + 1 + close]).ok()?;
    let values: Vec<f64> = text
        .split_whitespace()
        .filter_map(|token| token.parse().ok())
        .collect();
    if values.len() < 4 {
        return None;
    }
    let width = (values[2] - values[0]).abs();
    let height = (values[3] - values[1]).abs();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some((width.round() as u32, height.round() as u32))
}

fn pdf_page_count(data: &[u8]) -> Option<u32> {
    let mut count = 0u32;
    let mut offset = 0usize;
    while let Some(relative) = find_subslice(&data[offset..], b"/Type") {
        let position = offset + relative + b"/Type".len();
        let rest = &data[position..];
        let mut cursor = 0usize;
        while cursor < rest.len() && rest[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if rest[cursor..].starts_with(b"/Page") {
            let next = rest.get(cursor + 5).copied();
            let is_page = match next {
                None => true,
                Some(byte) => !byte.is_ascii_alphanumeric(),
            };
            if is_page {
                count += 1;
            }
        }
        offset = position;
    }
    (count > 0).then_some(count)
}

/// Same-directory sidecar path: `photo.jpg` -> `photo.xmp`.
pub fn sidecar_path_for(path: &Path) -> PathBuf {
    path.with_extension("xmp")
}

fn read_sidecar_xmp(path: &Path, warnings: &mut Vec<String>) -> Option<Vec<u8>> {
    if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xmp"))
    {
        return None;
    }
    let candidate = sidecar_path_for(path);
    let metadata = match fs::metadata(&candidate) {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return None,
    };
    if metadata.len() > MAX_METADATA_BLOCK_BYTES as u64 {
        warnings.push(format!(
            "Skipped oversized XMP sidecar '{}' ({} bytes; limit {} bytes)",
            candidate.display(),
            metadata.len(),
            MAX_METADATA_BLOCK_BYTES
        ));
        return None;
    }
    match fs::read(&candidate) {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            warnings.push(format!(
                "XMP sidecar '{}' unreadable: {error}",
                candidate.display()
            ));
            None
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn format_number(value: f64, decimals: usize) -> String {
    let formatted = format!("{value:.decimals$}");
    if formatted.contains('.') {
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    } else {
        formatted
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{} {} ({bytes} bytes)", format_number(value, 2), UNITS[unit])
}

fn format_system_time_utc(time: SystemTime) -> String {
    let Ok(duration) = time.duration_since(UNIX_EPOCH) else {
        return "Unknown (before Unix epoch)".to_string();
    };
    let seconds = duration.as_secs();
    let days = (seconds / 86_400) as i64;
    let seconds_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day % 3600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

fn enforce_text_limits(metadata: &mut FileMetadata) {
    let mut truncated = false;
    let cutoff = |value: &mut Option<String>, truncated: &mut bool| {
        if let Some(text) = value
            && text.chars().count() > MAX_TEXT_VALUE_CHARS
            && let Some((byte_index, _)) = text.char_indices().nth(MAX_TEXT_VALUE_CHARS)
        {
            text.truncate(byte_index);
            text.push('…');
            *truncated = true;
        }
    };

    if let Some(exif) = metadata.exif.as_mut() {
        cutoff(&mut exif.make, &mut truncated);
        cutoff(&mut exif.model, &mut truncated);
        cutoff(&mut exif.lens_model, &mut truncated);
        cutoff(&mut exif.software, &mut truncated);
    }
    if let Some(xmp) = metadata.xmp.as_mut() {
        cutoff(&mut xmp.title, &mut truncated);
        cutoff(&mut xmp.description, &mut truncated);
        cutoff(&mut xmp.creator, &mut truncated);
        for tag in &mut xmp.tags {
            if tag.chars().count() > MAX_TEXT_VALUE_CHARS
                && let Some((byte_index, _)) = tag.char_indices().nth(MAX_TEXT_VALUE_CHARS)
            {
                tag.truncate(byte_index);
                tag.push('…');
                truncated = true;
            }
        }
    }
    if let Some(iptc) = metadata.iptc.as_mut() {
        cutoff(&mut iptc.title, &mut truncated);
        cutoff(&mut iptc.description, &mut truncated);
        cutoff(&mut iptc.author, &mut truncated);
        cutoff(&mut iptc.copyright, &mut truncated);
        cutoff(&mut iptc.city, &mut truncated);
        cutoff(&mut iptc.country, &mut truncated);
        for keyword in &mut iptc.keywords {
            if keyword.chars().count() > MAX_TEXT_VALUE_CHARS
                && let Some((byte_index, _)) = keyword.char_indices().nth(MAX_TEXT_VALUE_CHARS)
            {
                keyword.truncate(byte_index);
                keyword.push('…');
                truncated = true;
            }
        }
    }
    if truncated {
        metadata.warnings.push(format!(
            "Long metadata text truncated to {MAX_TEXT_VALUE_CHARS} characters"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempFile {
        path: PathBuf,
    }

    impl TempFile {
        fn new(extension: &str, bytes: &[u8]) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-meta-test-{}-{id}.{extension}",
                std::process::id()
            ));
            fs::write(&path, bytes).expect("write metadata test fixture");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_file(sidecar_path_for(&self.path));
        }
    }

    fn png_chunk(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut chunk = Vec::new();
        chunk.extend_from_slice(&(content.len() as u32).to_be_bytes());
        chunk.extend_from_slice(kind);
        chunk.extend_from_slice(content);
        chunk.extend_from_slice(&[0, 0, 0, 0]);
        chunk
    }

    fn minimal_png(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        png.extend_from_slice(&png_chunk(b"IEND", &[]));
        png
    }

    fn jpeg_with_app1(payloads: &[Vec<u8>]) -> Vec<u8> {
        let mut jpeg = vec![0xFF, 0xD8];
        for payload in payloads {
            let length = u16::try_from(payload.len() + 2).expect("segment fits JPEG length");
            jpeg.extend_from_slice(&[0xFF, 0xE1]);
            jpeg.extend_from_slice(&length.to_be_bytes());
            jpeg.extend_from_slice(payload);
        }
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    fn exif_segment(tiff: &[u8]) -> Vec<u8> {
        let mut payload = EXIF_PREFIX.to_vec();
        payload.extend_from_slice(tiff);
        payload
    }

    fn xmp_segment(xml: &str) -> Vec<u8> {
        let mut payload = XMP_JPEG_PREFIX.to_vec();
        payload.extend_from_slice(xml.as_bytes());
        payload
    }

    fn sample_exif_tiff(with_gps: bool) -> Vec<u8> {
        let mut fields = vec![
            exif::Field {
                tag: Tag::Make,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![b"TestCam".to_vec()]),
            },
            exif::Field {
                tag: Tag::Model,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![b"Model X".to_vec()]),
            },
            exif::Field {
                tag: Tag::LensModel,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![b"24-70mm f/2.8".to_vec()]),
            },
            exif::Field {
                tag: Tag::FNumber,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![exif::Rational::from((28, 10))]),
            },
            exif::Field {
                tag: Tag::ExposureTime,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![exif::Rational::from((1, 125))]),
            },
            exif::Field {
                tag: Tag::PhotographicSensitivity,
                ifd_num: In::PRIMARY,
                value: Value::Short(vec![400]),
            },
            exif::Field {
                tag: Tag::FocalLength,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![exif::Rational::from((50, 1))]),
            },
            exif::Field {
                tag: Tag::DateTimeOriginal,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![b"2024:06:15 10:30:00".to_vec()]),
            },
        ];
        if with_gps {
            fields.push(exif::Field {
                tag: Tag::GPSLatitude,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![
                    exif::Rational::from((39, 1)),
                    exif::Rational::from((54, 1)),
                    exif::Rational::from((0, 1)),
                ]),
            });
            fields.push(exif::Field {
                tag: Tag::GPSLatitudeRef,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![b"N".to_vec()]),
            });
            fields.push(exif::Field {
                tag: Tag::GPSLongitude,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![
                    exif::Rational::from((116, 1)),
                    exif::Rational::from((24, 1)),
                    exif::Rational::from((0, 1)),
                ]),
            });
            fields.push(exif::Field {
                tag: Tag::GPSLongitudeRef,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![b"E".to_vec()]),
            });
            fields.push(exif::Field {
                tag: Tag::GPSAltitude,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![exif::Rational::from((50, 1))]),
            });
            fields.push(exif::Field {
                tag: Tag::GPSAltitudeRef,
                ifd_num: In::PRIMARY,
                value: Value::Byte(vec![0]),
            });
        }
        let mut writer = exif::experimental::Writer::new();
        for field in &fields {
            writer.push_field(field);
        }
        let mut buffer = Cursor::new(Vec::new());
        writer
            .write(&mut buffer, false)
            .expect("write synthetic EXIF");
        buffer.into_inner()
    }

    fn sample_xmp() -> &'static str {
        r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmp:Rating="5">
   <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Harbor at Night</rdf:li></rdf:Alt></dc:title>
   <dc:description><rdf:Alt><rdf:li xml:lang="x-default">A long exposure of the harbor.</rdf:li></rdf:Alt></dc:description>
   <dc:creator><rdf:Seq><rdf:li>Alice</rdf:li><rdf:li>Bob</rdf:li></rdf:Seq></dc:creator>
   <dc:subject><rdf:Bag><rdf:li>travel</rdf:li><rdf:li>night</rdf:li></rdf:Bag></dc:subject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#
    }

    #[test]
    fn parses_exif_camera_lens_exposure_time_and_gps() {
        let tiff = sample_exif_tiff(true);
        let jpeg = jpeg_with_app1(&[exif_segment(&tiff)]);
        let fixture = TempFile::new("jpg", &jpeg);

        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        assert_eq!(metadata.basic.format, "JPEG");
        let exif = metadata.exif.as_ref().expect("EXIF should parse");
        assert_eq!(exif.make.as_deref(), Some("TestCam"));
        assert_eq!(exif.model.as_deref(), Some("Model X"));
        assert_eq!(exif.lens_model.as_deref(), Some("24-70mm f/2.8"));
        assert_eq!(exif.aperture.as_deref(), Some("f/2.8"));
        assert_eq!(exif.shutter.as_deref(), Some("1/125 s"));
        assert_eq!(exif.iso.as_deref(), Some("ISO 400"));
        assert_eq!(exif.focal_length.as_deref(), Some("50 mm"));
        assert_eq!(exif.taken_at.as_deref(), Some("2024:06:15 10:30:00"));
        let gps = exif.gps.as_ref().expect("GPS should parse");
        assert!((gps.latitude.unwrap() - 39.9).abs() < 1e-9);
        assert!((gps.longitude.unwrap() - 116.4).abs() < 1e-9);
        assert_eq!(gps.altitude, Some(50.0));
        assert!(metadata.warnings.is_empty(), "{:?}", metadata.warnings);

        let sections = metadata.sections(false);
        let exif_section = sections
            .iter()
            .find(|section| section.title == "EXIF")
            .expect("EXIF section exists");
        let gps_field = exif_section
            .fields
            .iter()
            .find(|field| field.label == "GPS")
            .expect("GPS presence row exists");
        assert!(gps_field.value.contains("Yes"));
        assert!(gps_field.value.contains("hidden"));
        assert!(!gps_field.value.contains("39.900000"));
        assert!(!gps_field.value.contains("116.400000"));
    }

    #[test]
    fn parses_xmp_title_description_creator_tags_and_rating() {
        let jpeg = jpeg_with_app1(&[xmp_segment(sample_xmp())]);
        let fixture = TempFile::new("jpg", &jpeg);

        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        let xmp = metadata.xmp.as_ref().expect("XMP should parse");
        assert_eq!(xmp.title.as_deref(), Some("Harbor at Night"));
        assert_eq!(
            xmp.description.as_deref(),
            Some("A long exposure of the harbor.")
        );
        assert_eq!(xmp.creator.as_deref(), Some("Alice, Bob"));
        assert_eq!(xmp.tags, vec!["travel".to_string(), "night".to_string()]);
        assert_eq!(xmp.rating.as_deref(), Some("5"));

        let copy = metadata.to_copy_text(false);
        assert!(copy.contains("[XMP]"));
        assert!(copy.contains("Title: Harbor at Night"));
        assert!(copy.contains("Tags: travel, night"));
        assert!(copy.contains("Rating: 5 / 5"));
    }

    #[test]
    fn sidecar_xmp_overrides_embedded_and_labels_source() {
        let jpeg = jpeg_with_app1(&[xmp_segment(sample_xmp())]);
        let fixture = TempFile::new("jpg", &jpeg);
        let sidecar = sidecar_path_for(fixture.path());
        let sidecar_xml = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2"><dc:title><rdf:Alt><rdf:li xml:lang="x-default">Sidecar Title</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        fs::write(&sidecar, sidecar_xml).expect("write sidecar");

        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        let xmp = metadata.xmp.as_ref().expect("sidecar XMP should be displayed");
        assert_eq!(xmp.title.as_deref(), Some("Sidecar Title"));
        assert_eq!(xmp.rating.as_deref(), Some("2"));
        assert_eq!(xmp.sources.title, Some(MetadataSource::Sidecar));
        assert_eq!(xmp.sources.rating, Some(MetadataSource::Sidecar));
        // A valid sidecar overrides the embedded XMP block for display.
        assert!(xmp.description.is_none());
        let copy = metadata.to_copy_text(false);
        assert!(copy.contains("Title: Sidecar Title [sidecar]"));
        assert!(copy.contains("Rating: 2 / 5 [sidecar]"));

        fs::write(&sidecar, b"<broken").expect("write corrupt sidecar");
        let metadata = read_metadata(fixture.path()).expect("metadata should still read");
        let xmp = metadata.xmp.as_ref().expect("embedded XMP should fall back");
        assert_eq!(xmp.title.as_deref(), Some("Harbor at Night"));
        assert_eq!(xmp.sources.title, Some(MetadataSource::Embedded));
        assert!(
            metadata
                .warnings
                .iter()
                .any(|warning| warning.contains("XMP sidecar skipped")),
            "warnings: {:?}",
            metadata.warnings
        );
        assert_eq!(fs::read(&sidecar).expect("read sidecar"), b"<broken");
    }

    #[test]
    fn matching_sidecar_and_embedded_fields_report_embedded_source() {
        let xml = sample_xmp();
        let jpeg = jpeg_with_app1(&[xmp_segment(xml)]);
        let fixture = TempFile::new("jpg", &jpeg);
        fs::write(sidecar_path_for(fixture.path()), xml).expect("write matching sidecar");
        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        let xmp = metadata.xmp.as_ref().expect("XMP present");
        assert_eq!(xmp.sources.title, Some(MetadataSource::Embedded));
        assert_eq!(xmp.sources.description, Some(MetadataSource::Embedded));
        assert_eq!(xmp.sources.creator, Some(MetadataSource::Embedded));
        assert_eq!(xmp.sources.tags, Some(MetadataSource::Embedded));
        assert_eq!(xmp.sources.rating, Some(MetadataSource::Embedded));
        let copy = metadata.to_copy_text(false);
        assert!(copy.contains("Rating: 5 / 5 [embedded]"));
        assert!(!copy.contains("[sidecar]"));
    }

    #[test]
    fn file_without_metadata_omits_empty_sections_and_fields() {
        let png = minimal_png(4, 3);
        let fixture = TempFile::new("png", &png);

        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        assert_eq!(metadata.basic.format, "PNG");
        assert_eq!(metadata.basic.width, Some(4));
        assert_eq!(metadata.basic.height, Some(3));
        assert_eq!(metadata.basic.size_bytes, png.len() as u64);
        assert!(metadata.exif.is_none());
        assert!(metadata.xmp.is_none());
        assert!(metadata.iptc.is_none());
        assert!(metadata.warnings.is_empty());

        let sections = metadata.sections(false);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].title, "File");
        assert!(sections[0].fields.iter().all(|field| !field.value.is_empty()));
        assert!(!metadata.to_copy_text(false).contains("EXIF"));
        assert!(!metadata.to_copy_text(false).contains("XMP"));
        assert!(!metadata.to_copy_text(false).contains("IPTC"));
    }

    #[test]
    fn corrupt_exif_and_malformed_xmp_are_skipped_with_warnings() {
        let mut bad_exif = EXIF_PREFIX.to_vec();
        bad_exif.extend_from_slice(b"this is not TIFF data");
        let valid_xmp = xmp_segment(sample_xmp());
        let jpeg = jpeg_with_app1(&[bad_exif, valid_xmp]);
        let first = TempFile::new("jpg", &jpeg);
        let metadata = read_metadata(first.path()).expect("metadata should read");
        assert!(metadata.exif.is_none());
        assert!(metadata.xmp.is_some());
        assert!(
            metadata
                .warnings
                .iter()
                .any(|warning| warning.contains("EXIF skipped")),
            "warnings: {:?}",
            metadata.warnings
        );

        let valid_exif = exif_segment(&sample_exif_tiff(false));
        let malformed_xmp = xmp_segment("<x:xmpmeta><rdf:RDF><unclosed>");
        let jpeg = jpeg_with_app1(&[valid_exif, malformed_xmp]);
        let second = TempFile::new("jpg", &jpeg);
        let metadata = read_metadata(second.path()).expect("metadata should read");
        assert!(metadata.exif.is_some());
        assert!(metadata.xmp.is_none());
        assert!(
            metadata
                .warnings
                .iter()
                .any(|warning| warning.contains("XMP skipped") && warning.contains("malformed")),
            "warnings: {:?}",
            metadata.warnings
        );
    }

    #[test]
    fn oversized_metadata_block_is_skipped_without_affecting_other_metadata() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&8u32.to_be_bytes());
        ihdr.extend_from_slice(&8u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
        let exif = exif_segment(&sample_exif_tiff(false));
        // PNG eXIf stores the TIFF payload without the JPEG "Exif\0\0" prefix.
        png.extend_from_slice(&png_chunk(b"eXIf", strip_exif_prefix(&exif)));
        let mut itxt = XMP_PNG_KEYWORD.to_vec();
        itxt.extend_from_slice(&[0, 0, 0, 0, 0]); // NUL, uncompressed, method 0, empty lang/translated
        itxt.extend(std::iter::repeat_n(
            b'x',
            MAX_METADATA_BLOCK_BYTES + 16,
        ));
        png.extend_from_slice(&png_chunk(b"iTXt", &itxt));
        png.extend_from_slice(&png_chunk(b"IEND", &[]));
        let fixture = TempFile::new("png", &png);

        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        assert!(metadata.exif.is_some(), "other metadata should still parse");
        assert!(metadata.xmp.is_none());
        assert!(
            metadata
                .warnings
                .iter()
                .any(|warning| warning.contains("Skipped oversized XMP")),
            "warnings: {:?}",
            metadata.warnings
        );
    }

    #[test]
    fn gps_masking_hides_coordinates_until_explicitly_revealed() {
        let tiff = sample_exif_tiff(true);
        let jpeg = jpeg_with_app1(&[exif_segment(&tiff)]);
        let fixture = TempFile::new("jpg", &jpeg);
        let metadata = read_metadata(fixture.path()).expect("metadata should read");

        let masked = metadata.sections(false);
        let masked_gps = masked
            .iter()
            .flat_map(|section| section.fields.iter())
            .find(|field| field.label == "GPS")
            .expect("GPS row exists")
            .value
            .clone();
        assert!(masked_gps.contains("Yes"));
        assert!(masked_gps.contains("hidden"));
        assert!(!masked_gps.contains("39.9"));
        assert!(!masked_gps.contains("116.4"));
        assert!(!metadata.to_copy_text(false).contains("39.900000"));
        assert!(!metadata.to_copy_text(false).contains("116.400000"));

        let revealed = metadata.sections(true);
        let revealed_gps = revealed
            .iter()
            .flat_map(|section| section.fields.iter())
            .find(|field| field.label == "GPS")
            .expect("GPS row exists")
            .value
            .clone();
        assert!(revealed_gps.contains("lat 39.900000"));
        assert!(revealed_gps.contains("lon 116.400000"));
        assert!(revealed_gps.contains("alt 50.0 m"));
        assert!(metadata.to_copy_text(true).contains("lat 39.900000"));
    }

    #[test]
    fn parses_iptc_from_jpeg_photoshop_resource() {
        let mut iptc = Vec::new();
        for (record, dataset, value) in [
            (2u8, 5u8, "IPTC Title"),
            (2u8, 80u8, "Carol"),
            (2u8, 25u8, "tag-one"),
            (2u8, 25u8, "tag-two"),
            (2u8, 120u8, "IPTC description"),
        ] {
            iptc.push(0x1C);
            iptc.push(record);
            iptc.push(dataset);
            iptc.extend_from_slice(&(value.len() as u16).to_be_bytes());
            iptc.extend_from_slice(value.as_bytes());
        }
        let mut app13 = PHOTOSHOP_PREFIX.to_vec();
        app13.extend_from_slice(b"8BIM");
        app13.extend_from_slice(&IPTC_RESOURCE_ID.to_be_bytes());
        app13.extend_from_slice(&[0, 0]); // empty Pascal name, even padded
        app13.extend_from_slice(&(iptc.len() as u32).to_be_bytes());
        app13.extend_from_slice(&iptc);
        let mut jpeg = vec![0xFF, 0xD8];
        let length = u16::try_from(app13.len() + 2).expect("APP13 fits");
        jpeg.extend_from_slice(&[0xFF, 0xED]);
        jpeg.extend_from_slice(&length.to_be_bytes());
        jpeg.extend_from_slice(&app13);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let fixture = TempFile::new("jpg", &jpeg);

        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        let iptc = metadata.iptc.as_ref().expect("IPTC should parse");
        assert_eq!(iptc.title.as_deref(), Some("IPTC Title"));
        assert_eq!(iptc.author.as_deref(), Some("Carol"));
        assert_eq!(
            iptc.keywords,
            vec!["tag-one".to_string(), "tag-two".to_string()]
        );
        assert_eq!(iptc.description.as_deref(), Some("IPTC description"));
    }

    #[test]
    fn parses_svg_dimensions_and_embedded_xmp_metadata() {
        let svg = r##"<?xml version="1.0"?>
<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180">
  <title>Fallback Title</title>
  <metadata>
    <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4">
        <dc:title><rdf:Alt><rdf:li xml:lang="x-default">SVG XMP Title</rdf:li></rdf:Alt></dc:title>
        <dc:creator><rdf:Seq><rdf:li>Dana</rdf:li></rdf:Seq></dc:creator>
        <dc:subject><rdf:Bag><rdf:li>vector</rdf:li></rdf:Bag></dc:subject>
      </rdf:Description>
    </rdf:RDF>
  </metadata>
  <rect width="320" height="180" fill="red"/>
</svg>"##;
        let fixture = TempFile::new("svg", svg.as_bytes());
        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        assert_eq!(metadata.basic.format, "SVG");
        assert_eq!(metadata.basic.width, Some(320));
        assert_eq!(metadata.basic.height, Some(180));
        let xmp = metadata.xmp.as_ref().expect("SVG XMP should parse");
        assert_eq!(xmp.title.as_deref(), Some("SVG XMP Title"));
        assert_eq!(xmp.creator.as_deref(), Some("Dana"));
        assert_eq!(xmp.tags, vec!["vector".to_string()]);
        assert_eq!(xmp.rating.as_deref(), Some("4"));
        assert!(metadata.warnings.is_empty(), "{:?}", metadata.warnings);
    }

    #[test]
    fn parses_pdf_basic_info_and_embedded_xmp() {
        let pdf = format!(
            "%PDF-1.7\n1 0 obj\n<< /Type /Page /MediaBox [0 0 612 792] >>\nendobj\n2 0 obj\n<</Type /Pages /Count 1>>\nendobj\nstream\n{}\nendstream\n%%EOF\n",
            sample_xmp()
        );
        let fixture = TempFile::new("pdf", pdf.as_bytes());
        let metadata = read_metadata(fixture.path()).expect("metadata should read");
        assert_eq!(metadata.basic.format, "PDF");
        assert_eq!(metadata.basic.width, Some(612));
        assert_eq!(metadata.basic.height, Some(792));
        assert_eq!(metadata.basic.dimension_unit, "pt");
        assert_eq!(metadata.basic.pages, Some(1));
        let xmp = metadata.xmp.as_ref().expect("PDF XMP should parse");
        assert_eq!(xmp.title.as_deref(), Some("Harbor at Night"));
    }
}
