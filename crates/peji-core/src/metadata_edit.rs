//! Non-destructive metadata editing via `.xmp` sidecar files.
//!
//! This module never opens the original image/PDF/SVG for writing. It only
//! stages edits in memory, computes Before/After diffs, and writes a standard
//! XMP RDF sidecar (`photo.jpg` -> `photo.xmp`) with a temporary file +
//! `fsync` + atomic rename. Unknown sidecar fields are preserved verbatim.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use roxmltree::{Document, Node};

use crate::metadata::{MAX_METADATA_BLOCK_BYTES, MetadataSource, XmpInfo, sidecar_path_for};

const DC_NS: &str = "http://purl.org/dc/elements/1.1/";
const XMP_NS: &str = "http://ns.adobe.com/xap/1.0/";
const RDF_NS: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum MetadataEditError {
    NoPendingChanges,
    NothingToUndo,
    PendingChangesBlockUndo,
    InvalidRating(u8),
    UnsupportedTextField(EditableField),
    EmptyTag,
    SidecarTooLarge { path: PathBuf, size: u64 },
    CorruptSidecar { path: PathBuf, reason: String },
    Io { path: PathBuf, source: std::io::Error },
}

impl MetadataEditError {
    fn with_path(self, path: &Path) -> Self {
        match self {
            Self::CorruptSidecar { reason, .. } => Self::CorruptSidecar {
                path: path.to_path_buf(),
                reason,
            },
            Self::SidecarTooLarge { size, .. } => Self::SidecarTooLarge {
                path: path.to_path_buf(),
                size,
            },
            Self::Io { source, .. } => Self::Io {
                path: path.to_path_buf(),
                source,
            },
            other => other,
        }
    }
}

impl std::fmt::Display for MetadataEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPendingChanges => write!(f, "no pending metadata changes"),
            Self::NothingToUndo => write!(f, "nothing to undo"),
            Self::PendingChangesBlockUndo => write!(
                f,
                "pending metadata changes exist; run /meta apply or /meta discard before /meta undo"
            ),
            Self::InvalidRating(value) => {
                write!(f, "rating must be between 0 and 5, got {value}")
            }
            Self::UnsupportedTextField(field) => {
                write!(f, "field '{}' cannot be set as text", field.label())
            }
            Self::EmptyTag => write!(f, "tag must not be empty"),
            Self::SidecarTooLarge { path, size } => write!(
                f,
                "refusing to overwrite oversized sidecar '{}' ({} bytes; limit {} bytes)",
                path.display(),
                size,
                MAX_METADATA_BLOCK_BYTES
            ),
            Self::CorruptSidecar { path, reason } => write!(
                f,
                "refusing to overwrite corrupt XMP sidecar '{}': {reason}",
                path.display()
            ),
            Self::Io { path, source } => {
                write!(f, "unable to access '{}': {source}", path.display())
            }
        }
    }
}

impl std::error::Error for MetadataEditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditableField {
    Title,
    Description,
    Author,
    Tags,
    Rating,
}

impl EditableField {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "title" => Some(Self::Title),
            "description" => Some(Self::Description),
            "author" => Some(Self::Author),
            "tags" | "tag" => Some(Self::Tags),
            "rating" => Some(Self::Rating),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Title => "Title",
            Self::Description => "Description",
            Self::Author => "Author",
            Self::Tags => "Tags",
            Self::Rating => "Rating",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EditableMetadata {
    pub title: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub tags: Vec<String>,
    pub rating: Option<u8>,
}

impl EditableMetadata {
    pub fn from_xmp(xmp: Option<&XmpInfo>) -> Self {
        let rating = xmp
            .and_then(|xmp| xmp.rating.as_deref())
            .and_then(|raw| raw.trim().parse::<u8>().ok())
            .filter(|&value| value <= 5);
        Self {
            title: xmp.and_then(|xmp| xmp.title.clone()),
            description: xmp.and_then(|xmp| xmp.description.clone()),
            author: xmp.and_then(|xmp| xmp.creator.clone()),
            tags: xmp.map(|xmp| xmp.tags.clone()).unwrap_or_default(),
            rating,
        }
    }

    pub fn to_xmp_info(&self, source: MetadataSource) -> Option<XmpInfo> {
        let mut info = XmpInfo::default();
        if let Some(title) = &self.title {
            info.title = Some(title.clone());
            info.sources.title = Some(source);
        }
        if let Some(description) = &self.description {
            info.description = Some(description.clone());
            info.sources.description = Some(source);
        }
        if let Some(author) = &self.author {
            info.creator = Some(author.clone());
            info.sources.creator = Some(source);
        }
        if !self.tags.is_empty() {
            info.tags = self.tags.clone();
            info.sources.tags = Some(source);
        }
        if let Some(rating) = self.rating {
            info.rating = Some(rating.to_string());
            info.sources.rating = Some(source);
        }
        (!info.is_empty()).then_some(info)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change<T> {
    pub before: T,
    pub after: T,
}

/// The full pending edit set relative to the file's current effective XMP.
/// Each populated field carries Before/After values for diff display.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MetadataPatch {
    pub title: Option<Change<Option<String>>>,
    pub description: Option<Change<Option<String>>>,
    pub author: Option<Change<Option<String>>>,
    pub tags: Option<Change<Vec<String>>>,
    pub rating: Option<Change<Option<u8>>>,
}

impl MetadataPatch {
    pub fn between(before: &EditableMetadata, after: &EditableMetadata) -> Self {
        let text_change = |before: &Option<String>, after: &Option<String>| {
            (before != after).then(|| Change {
                before: before.clone(),
                after: after.clone(),
            })
        };
        Self {
            title: text_change(&before.title, &after.title),
            description: text_change(&before.description, &after.description),
            author: text_change(&before.author, &after.author),
            tags: (before.tags != after.tags).then(|| Change {
                before: before.tags.clone(),
                after: after.tags.clone(),
            }),
            rating: (before.rating != after.rating).then_some(Change {
                before: before.rating,
                after: after.rating,
            }),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.description.is_none()
            && self.author.is_none()
            && self.tags.is_none()
            && self.rating.is_none()
    }

    pub fn diff_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(change) = &self.title {
            lines.push(diff_line(
                EditableField::Title,
                format_optional_text(&change.before),
                format_optional_text(&change.after),
            ));
        }
        if let Some(change) = &self.description {
            lines.push(diff_line(
                EditableField::Description,
                format_optional_text(&change.before),
                format_optional_text(&change.after),
            ));
        }
        if let Some(change) = &self.author {
            lines.push(diff_line(
                EditableField::Author,
                format_optional_text(&change.before),
                format_optional_text(&change.after),
            ));
        }
        if let Some(change) = &self.tags {
            lines.push(diff_line(
                EditableField::Tags,
                format_tags(&change.before),
                format_tags(&change.after),
            ));
        }
        if let Some(change) = &self.rating {
            lines.push(diff_line(
                EditableField::Rating,
                format_rating(change.before),
                format_rating(change.after),
            ));
        }
        lines
    }

    pub fn summary(&self) -> String {
        self.diff_lines().join("\n")
    }

    pub fn apply_to(&self, base: &EditableMetadata) -> EditableMetadata {
        let mut out = base.clone();
        if let Some(change) = &self.title {
            out.title = change.after.clone();
        }
        if let Some(change) = &self.description {
            out.description = change.after.clone();
        }
        if let Some(change) = &self.author {
            out.author = change.after.clone();
        }
        if let Some(change) = &self.tags {
            out.tags = change.after.clone();
        }
        if let Some(change) = &self.rating {
            out.rating = change.after;
        }
        out
    }
}

fn diff_line(field: EditableField, before: String, after: String) -> String {
    format!("{}: {before} → {after}", field.label())
}

fn format_optional_text(value: &Option<String>) -> String {
    match value {
        Some(text) => format!("\"{}\"", text.replace('\n', "\\n").replace('\r', "")),
        None => "(unset)".to_string(),
    }
}

fn format_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "(none)".to_string()
    } else {
        tags.join(", ")
    }
}

fn format_rating(rating: Option<u8>) -> String {
    match rating {
        Some(value) => value.to_string(),
        None => "(unset)".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoRecord {
    pub sidecar_path: PathBuf,
    pub previous_sidecar: Option<Vec<u8>>,
    pub previous_fields: EditableMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub sidecar_path: PathBuf,
    pub content: String,
    pub dry_run: bool,
    pub patch: MetadataPatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub sidecar_path: PathBuf,
    pub restored_sidecar: bool,
    pub fields: EditableMetadata,
}

/// In-memory editing session for one file's `.xmp` sidecar.
#[derive(Debug, Clone)]
pub struct MetadataEditor {
    pub path: PathBuf,
    pub sidecar_path: PathBuf,
    pub base: EditableMetadata,
    pub staged: EditableMetadata,
    undo_stack: Vec<UndoRecord>,
}

impl MetadataEditor {
    pub fn new(path: &Path, effective_xmp: Option<&XmpInfo>) -> Self {
        let base = EditableMetadata::from_xmp(effective_xmp);
        Self {
            path: path.to_path_buf(),
            sidecar_path: sidecar_path_for(path),
            staged: base.clone(),
            base,
            undo_stack: Vec::new(),
        }
    }

    pub fn has_pending(&self) -> bool {
        self.base != self.staged
    }

    pub fn patch(&self) -> MetadataPatch {
        MetadataPatch::between(&self.base, &self.staged)
    }

    pub fn diff_lines(&self) -> Vec<String> {
        self.patch().diff_lines()
    }

    pub fn take_undo_stack(&mut self) -> Vec<UndoRecord> {
        std::mem::take(&mut self.undo_stack)
    }

    pub fn restore_undo_stack(&mut self, mut stack: Vec<UndoRecord>) {
        stack.append(&mut self.undo_stack);
        self.undo_stack = stack;
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    pub fn set_text(
        &mut self,
        field: EditableField,
        value: impl Into<String>,
    ) -> Result<MetadataPatch, MetadataEditError> {
        let value = value.into();
        let trimmed = value.trim();
        let new_value = (!trimmed.is_empty()).then(|| trimmed.to_string());
        match field {
            EditableField::Title => self.staged.title = new_value,
            EditableField::Description => self.staged.description = new_value,
            EditableField::Author => self.staged.author = new_value,
            EditableField::Tags | EditableField::Rating => {
                return Err(MetadataEditError::UnsupportedTextField(field));
            }
        }
        Ok(self.patch())
    }

    pub fn set_rating(&mut self, rating: u8) -> Result<MetadataPatch, MetadataEditError> {
        if rating > 5 {
            return Err(MetadataEditError::InvalidRating(rating));
        }
        self.staged.rating = Some(rating);
        Ok(self.patch())
    }

    pub fn add_tag(&mut self, tag: &str) -> Result<MetadataPatch, MetadataEditError> {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err(MetadataEditError::EmptyTag);
        }
        if !self.staged.tags.iter().any(|existing| existing == tag) {
            self.staged.tags.push(tag.to_string());
        }
        Ok(self.patch())
    }

    pub fn remove_tag(&mut self, tag: &str) -> Result<MetadataPatch, MetadataEditError> {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err(MetadataEditError::EmptyTag);
        }
        self.staged.tags.retain(|existing| existing != tag);
        Ok(self.patch())
    }

    pub fn unset(&mut self, field: EditableField) -> Result<MetadataPatch, MetadataEditError> {
        match field {
            EditableField::Title => self.staged.title = None,
            EditableField::Description => self.staged.description = None,
            EditableField::Author => self.staged.author = None,
            EditableField::Tags => self.staged.tags.clear(),
            EditableField::Rating => self.staged.rating = None,
        }
        Ok(self.patch())
    }

    pub fn discard(&mut self) {
        self.staged = self.base.clone();
    }

    pub fn apply(&mut self, dry_run: bool) -> Result<ApplyOutcome, MetadataEditError> {
        let patch = self.patch();
        if patch.is_empty() {
            return Err(MetadataEditError::NoPendingChanges);
        }
        let existing = read_sidecar_bytes(&self.sidecar_path)?;
        let content = merge_sidecar_xmp(existing.as_deref(), &self.staged)
            .map_err(|error| error.with_path(&self.sidecar_path))?;
        if !dry_run {
            atomic_write(&self.sidecar_path, content.as_bytes())?;
            self.undo_stack.push(UndoRecord {
                sidecar_path: self.sidecar_path.clone(),
                previous_sidecar: existing,
                previous_fields: self.base.clone(),
            });
            self.base = self.staged.clone();
        }
        Ok(ApplyOutcome {
            sidecar_path: self.sidecar_path.clone(),
            content,
            dry_run,
            patch,
        })
    }

    pub fn undo(&mut self) -> Result<UndoOutcome, MetadataEditError> {
        if self.has_pending() {
            return Err(MetadataEditError::PendingChangesBlockUndo);
        }
        let Some(record) = self.undo_stack.pop() else {
            return Err(MetadataEditError::NothingToUndo);
        };
        let result = match &record.previous_sidecar {
            Some(bytes) => atomic_write(&record.sidecar_path, bytes),
            None => match fs::remove_file(&record.sidecar_path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(MetadataEditError::Io {
                    path: record.sidecar_path.clone(),
                    source,
                }),
            },
        };
        if let Err(error) = result {
            self.undo_stack.push(record);
            return Err(error);
        }
        self.base = record.previous_fields.clone();
        self.staged = record.previous_fields.clone();
        Ok(UndoOutcome {
            sidecar_path: record.sidecar_path,
            restored_sidecar: record.previous_sidecar.is_some(),
            fields: record.previous_fields,
        })
    }
}

fn read_sidecar_bytes(path: &Path) -> Result<Option<Vec<u8>>, MetadataEditError> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(MetadataEditError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if !metadata.is_file() {
        return Err(MetadataEditError::CorruptSidecar {
            path: path.to_path_buf(),
            reason: "sidecar path is not a regular file".to_string(),
        });
    }
    if metadata.len() > MAX_METADATA_BLOCK_BYTES as u64 {
        return Err(MetadataEditError::SidecarTooLarge {
            path: path.to_path_buf(),
            size: metadata.len(),
        });
    }
    fs::read(path)
        .map(Some)
        .map_err(|source| MetadataEditError::Io {
            path: path.to_path_buf(),
            source,
        })
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), MetadataEditError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sidecar.xmp".to_string());
    let temp_name = format!(
        ".{file_name}.peji-tmp-{}-{}",
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    );
    let temp_path = parent.join(temp_name);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        Ok(())
    })();
    if let Err(source) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(MetadataEditError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

/// Merge managed fields into an existing XMP sidecar (preserving unknown
/// fields verbatim) or generate a new standard XMP RDF packet.
pub fn merge_sidecar_xmp(
    existing: Option<&[u8]>,
    target: &EditableMetadata,
) -> Result<String, MetadataEditError> {
    match existing {
        None => Ok(generate_sidecar_xmp(target)),
        Some(bytes) => update_existing_sidecar(bytes, target),
    }
}

fn generate_sidecar_xmp(target: &EditableMetadata) -> String {
    let properties = render_properties_xml(target, 3);
    let mut out = String::new();
    out.push_str("<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n");
    out.push_str("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Peji\">\n");
    out.push_str(&format!(
        " <rdf:RDF xmlns:rdf=\"{RDF_NS}\">\n"
    ));
    out.push_str("  <rdf:Description rdf:about=\"\"\n");
    out.push_str(&format!("    xmlns:dc=\"{DC_NS}\"\n"));
    out.push_str(&format!("    xmlns:xmp=\"{XMP_NS}\""));
    if let Some(rating) = target.rating {
        out.push_str(&format!(" xmp:Rating=\"{rating}\""));
    }
    if properties.is_empty() {
        out.push_str("/>\n");
    } else {
        out.push_str(">\n");
        out.push_str(&properties);
        out.push_str("\n  </rdf:Description>\n");
    }
    out.push_str(" </rdf:RDF>\n");
    out.push_str("</x:xmpmeta>\n");
    out.push_str("<?xpacket end=\"w\"?>");
    out
}

fn update_existing_sidecar(
    bytes: &[u8],
    target: &EditableMetadata,
) -> Result<String, MetadataEditError> {
    let source = std::str::from_utf8(bytes).map_err(|error| MetadataEditError::CorruptSidecar {
        path: PathBuf::new(),
        reason: format!("sidecar is not valid UTF-8 ({error})"),
    })?;
    let document =
        Document::parse(source).map_err(|error| MetadataEditError::CorruptSidecar {
            path: PathBuf::new(),
            reason: format!("malformed XML ({error})"),
        })?;
    let description = document
        .descendants()
        .find(|node| {
            node.is_element()
                && node.tag_name().name() == "Description"
                && node.tag_name().namespace() == Some(RDF_NS)
        })
        .or_else(|| {
            document.descendants().find(|node| {
                node.is_element()
                    && node.tag_name().name() == "Description"
                    && node.tag_name().namespace().is_none()
            })
        })
        .ok_or_else(|| MetadataEditError::CorruptSidecar {
            path: PathBuf::new(),
            reason: "missing rdf:Description element".to_string(),
        })?;

    let desc_range = description.range();
    let tag_start = desc_range.start;
    let open_end = find_open_tag_end(source, tag_start).ok_or_else(|| {
        MetadataEditError::CorruptSidecar {
            path: PathBuf::new(),
            reason: "malformed rdf:Description start tag".to_string(),
        }
    })?;
    let mut open_tag = source[tag_start..open_end].to_string();

    let mut attribute_removals: Vec<(usize, usize)> = description
        .attributes()
        .filter(|attribute| is_managed_attribute(attribute.name(), attribute.namespace()))
        .map(|attribute| {
            let range = attribute.range();
            (range.start - tag_start, range.end - tag_start)
        })
        .collect();
    attribute_removals.sort_by_key(|range| std::cmp::Reverse(range.0));
    for (start, end) in attribute_removals {
        if start <= end && end <= open_tag.len() {
            open_tag.replace_range(start..end, "");
        }
    }

    let name_end = open_tag.as_bytes()[1..]
        .iter()
        .position(|&byte| byte.is_ascii_whitespace() || byte == b'/' || byte == b'>')
        .map(|position| position + 1)
        .unwrap_or(open_tag.len());
    let tag_name = open_tag[1..name_end].to_string();
    let content_end = if open_tag.ends_with("/>") {
        open_tag.len() - 2
    } else if open_tag.ends_with('>') {
        open_tag.len() - 1
    } else {
        open_tag.len()
    };
    let mut tag_body = open_tag[..content_end].to_string();

    let needs_dc = target.title.is_some()
        || target.description.is_some()
        || target.author.is_some()
        || !target.tags.is_empty();
    if needs_dc && description.lookup_namespace_uri(Some("rdf")) != Some(RDF_NS) {
        tag_body.push_str(&format!(" xmlns:rdf=\"{RDF_NS}\""));
    }
    if needs_dc && description.lookup_namespace_uri(Some("dc")) != Some(DC_NS) {
        tag_body.push_str(&format!(" xmlns:dc=\"{DC_NS}\""));
    }
    if target.rating.is_some() && description.lookup_namespace_uri(Some("xmp")) != Some(XMP_NS) {
        tag_body.push_str(&format!(" xmlns:xmp=\"{XMP_NS}\""));
    }
    if let Some(rating) = target.rating {
        tag_body.push_str(&format!(" xmp:Rating=\"{rating}\""));
    }

    let mut inner = String::new();
    for child in description.children() {
        if child.is_element() && is_managed_element(child) {
            continue;
        }
        if let Some(slice) = source.get(child.range()) {
            inner.push_str(slice);
        }
    }
    let properties = render_properties_xml(target, 3);
    if !properties.is_empty() {
        inner.push('\n');
        inner.push_str(&properties);
        inner.push('\n');
    }

    let reconstructed = format!("{tag_body}>{inner}</{tag_name}>");
    let mut result = String::with_capacity(source.len() + reconstructed.len());
    result.push_str(&source[..desc_range.start]);
    result.push_str(&reconstructed);
    result.push_str(&source[desc_range.end..]);
    if let Err(error) = Document::parse(&result) {
        return Err(MetadataEditError::CorruptSidecar {
            path: PathBuf::new(),
            reason: format!("failed to serialize merged XMP ({error})"),
        });
    }
    Ok(result)
}

fn find_open_tag_end(source: &str, tag_start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut quote = None;
    let mut index = tag_start;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(active) => {
                if byte == active {
                    quote = None;
                }
            }
            None => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Some(index + 1),
                _ => {}
            },
        }
        index += 1;
    }
    None
}

fn is_managed_element(node: Node<'_, '_>) -> bool {
    is_managed_name(node.tag_name().name(), node.tag_name().namespace())
}

fn is_managed_attribute(name: &str, namespace: Option<&str>) -> bool {
    is_managed_name(name, namespace)
}

fn is_managed_name(name: &str, namespace: Option<&str>) -> bool {
    match name {
        "title" | "description" | "creator" | "subject" => {
            namespace == Some(DC_NS) || namespace.is_none()
        }
        "Rating" => namespace == Some(XMP_NS) || namespace.is_none(),
        _ => false,
    }
}

fn render_properties_xml(target: &EditableMetadata, indent: usize) -> String {
    let pad = " ".repeat(indent);
    let mut properties = Vec::new();
    if let Some(title) = &target.title {
        properties.push(format!(
            "{pad}<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:title>",
            escape_xml_text(title)
        ));
    }
    if let Some(description) = &target.description {
        properties.push(format!(
            "{pad}<dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></dc:description>",
            escape_xml_text(description)
        ));
    }
    if let Some(author) = &target.author {
        properties.push(format!(
            "{pad}<dc:creator><rdf:Seq><rdf:li>{}</rdf:li></rdf:Seq></dc:creator>",
            escape_xml_text(author)
        ));
    }
    if !target.tags.is_empty() {
        let mut items = String::new();
        for tag in &target.tags {
            items.push_str(&format!("<rdf:li>{}</rdf:li>", escape_xml_text(tag)));
        }
        properties.push(format!(
            "{pad}<dc:subject><rdf:Bag>{items}</rdf:Bag></dc:subject>"
        ));
    }
    properties.join("\n")
}

fn escape_xml_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::parse_xmp_bytes;
    use std::sync::atomic::AtomicU64;

    static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-meta-edit-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn join(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn base_xmp() -> XmpInfo {
        XmpInfo {
            title: Some("Old Title".to_string()),
            description: None,
            creator: Some("Old Author".to_string()),
            tags: vec!["travel".to_string()],
            rating: Some("3".to_string()),
            ..XmpInfo::default()
        }
    }

    #[test]
    fn patch_diff_generates_before_after_summary() {
        let before = EditableMetadata {
            title: None,
            description: Some("Old".to_string()),
            author: Some("Alice".to_string()),
            tags: vec!["travel".to_string()],
            rating: Some(3),
        };
        let after = EditableMetadata {
            title: Some("New".to_string()),
            description: Some("Old".to_string()),
            author: Some("Alice".to_string()),
            tags: vec!["travel".to_string(), "night".to_string()],
            rating: Some(5),
        };
        let patch = MetadataPatch::between(&before, &after);
        assert!(patch.description.is_none());
        assert!(patch.author.is_none());
        let lines = patch.diff_lines();
        assert!(lines.iter().any(|line| line == "Rating: 3 → 5"));
        assert!(
            lines
                .iter()
                .any(|line| line == "Title: (unset) → \"New\"")
        );
        assert!(lines.iter().any(|line| line == "Tags: travel → travel, night"));
        assert_eq!(patch.apply_to(&before), after);
        assert_eq!(patch.summary(), lines.join("\n"));
    }

    #[test]
    fn editor_handles_tag_add_remove_unset_and_discard() {
        let mut editor = MetadataEditor::new(Path::new("photo.jpg"), Some(&base_xmp()));
        let patch = editor.add_tag("night").expect("add tag");
        assert!(patch.diff_lines().iter().any(|line| line.contains("night")));
        assert_eq!(editor.staged.tags, vec!["travel", "night"]);
        editor.add_tag("night").expect("duplicate tag is idempotent");
        assert_eq!(editor.staged.tags, vec!["travel", "night"]);

        editor.remove_tag("travel").expect("remove tag");
        assert_eq!(editor.staged.tags, vec!["night"]);
        assert!(editor.remove_tag("missing").is_ok());
        assert_eq!(editor.staged.tags, vec!["night"]);

        editor.unset(EditableField::Rating).expect("unset rating");
        assert_eq!(editor.staged.rating, None);
        assert!(editor.has_pending());
        assert!(
            editor
                .patch()
                .diff_lines()
                .iter()
                .any(|line| line.contains("Rating: 3 → (unset)"))
        );

        editor.discard();
        assert!(!editor.has_pending());
        assert_eq!(editor.staged, editor.base);
    }

    #[test]
    fn editor_rejects_out_of_range_rating() {
        let mut editor = MetadataEditor::new(Path::new("photo.jpg"), Some(&base_xmp()));
        assert!(matches!(
            editor.set_rating(6),
            Err(MetadataEditError::InvalidRating(6))
        ));
        assert!(matches!(
            editor.set_rating(255),
            Err(MetadataEditError::InvalidRating(255))
        ));
        assert!(editor.set_rating(0).is_ok());
        assert_eq!(editor.staged.rating, Some(0));
        assert!(editor.set_rating(5).is_ok());
        assert_eq!(editor.staged.rating, Some(5));
    }

    #[test]
    fn sidecar_merge_preserves_unknown_fields_and_updates_known_fields() {
        let existing = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"
    xmlns:custom="urn:example:custom"
    xmp:CreatorTool="ExistingTool"
    custom:Flag="keep"
    xmp:Rating="2">
   <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Old</rdf:li></rdf:Alt></dc:title>
   <dc:subject><rdf:Bag><rdf:li>old</rdf:li></rdf:Bag></dc:subject>
   <photoshop:Headline>Keep me</photoshop:Headline>
   <custom:Color>blue</custom:Color>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;
        let target = EditableMetadata {
            title: Some("New <Title> & Co".to_string()),
            description: Some("Description".to_string()),
            author: Some("Alice".to_string()),
            tags: vec!["travel".to_string(), "night".to_string()],
            rating: Some(5),
        };
        let merged = merge_sidecar_xmp(Some(existing), &target).expect("merge sidecar");
        assert!(merged.contains("xmp:CreatorTool=\"ExistingTool\""));
        assert!(merged.contains("custom:Flag=\"keep\""));
        assert!(merged.contains("<photoshop:Headline>Keep me</photoshop:Headline>"));
        assert!(merged.contains("<custom:Color>blue</custom:Color>"));
        assert!(merged.contains("xmp:Rating=\"5\""));
        assert!(!merged.contains("xmp:Rating=\"2\""));
        let parsed = parse_xmp_bytes(merged.as_bytes())
            .expect("output is valid XML")
            .expect("output contains XMP");
        assert_eq!(parsed.title.as_deref(), Some("New <Title> & Co"));
        assert_eq!(parsed.description.as_deref(), Some("Description"));
        assert_eq!(parsed.creator.as_deref(), Some("Alice"));
        assert_eq!(parsed.tags, vec!["travel".to_string(), "night".to_string()]);
        assert_eq!(parsed.rating.as_deref(), Some("5"));
    }

    #[test]
    fn merge_generates_standard_xmp_for_new_sidecar() {
        let target = EditableMetadata {
            title: Some("Hello".to_string()),
            description: None,
            author: Some("Dana".to_string()),
            tags: vec!["one".to_string()],
            rating: Some(4),
        };
        let content = merge_sidecar_xmp(None, &target).expect("generate sidecar");
        assert!(content.contains("<?xpacket begin="));
        assert!(content.contains("<rdf:RDF"));
        assert!(content.contains("xmlns:dc="));
        assert!(content.contains("xmp:Rating=\"4\""));
        assert!(content.contains("<dc:title>"));
        assert!(content.contains("<dc:creator>"));
        assert!(content.contains("<dc:subject>"));
        let parsed = parse_xmp_bytes(content.as_bytes())
            .expect("valid XML")
            .expect("XMP present");
        assert_eq!(parsed.title.as_deref(), Some("Hello"));
        assert_eq!(parsed.creator.as_deref(), Some("Dana"));
        assert_eq!(parsed.tags, vec!["one".to_string()]);
        assert_eq!(parsed.rating.as_deref(), Some("4"));
    }

    #[test]
    fn merge_handles_self_closing_description_and_escapes_text() {
        let existing = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"/></rdf:RDF></x:xmpmeta>"#;
        let target = EditableMetadata {
            title: Some("A & B < C".to_string()),
            ..EditableMetadata::default()
        };
        let merged = merge_sidecar_xmp(Some(existing.as_bytes()), &target).expect("merge");
        assert!(merged.contains("&amp;"));
        let parsed = parse_xmp_bytes(merged.as_bytes())
            .expect("valid XML")
            .expect("XMP present");
        assert_eq!(parsed.title.as_deref(), Some("A & B < C"));
    }

    #[test]
    fn dry_run_does_not_write_and_apply_leaves_original_untouched() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        let original_bytes = b"original-image-bytes-must-not-change";
        fs::write(&photo, original_bytes).expect("write original");
        let mut editor = MetadataEditor::new(&photo, Some(&base_xmp()));
        editor.set_rating(5).expect("set rating");
        editor.add_tag("night").expect("add tag");

        let dry = editor.apply(true).expect("dry run");
        assert!(dry.dry_run);
        assert!(dry.content.contains("xmp:Rating=\"5\""));
        assert!(!dry.sidecar_path.exists(), "dry-run must not create sidecar");
        assert_eq!(
            fs::read(&photo).expect("read original"),
            original_bytes,
            "original file must stay byte-identical"
        );

        let applied = editor.apply(false).expect("apply");
        assert!(!applied.dry_run);
        assert_eq!(
            fs::read(&applied.sidecar_path).expect("read applied sidecar"),
            applied.content.as_bytes()
        );
        assert_eq!(
            fs::read(&photo).expect("read original"),
            original_bytes,
            "original file must stay byte-identical after apply"
        );
        assert!(!editor.has_pending());
        assert_eq!(editor.undo_depth(), 1);
    }

    #[test]
    fn undo_restores_previous_sidecar_bytes_or_removes_new_sidecar() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        fs::write(&photo, b"original").expect("write original");

        let mut editor = MetadataEditor::new(&photo, Some(&base_xmp()));
        editor.set_rating(5).expect("set rating");
        editor.apply(false).expect("first apply creates sidecar");
        let sidecar = sidecar_path_for(&photo);
        assert!(sidecar.exists());

        let undo = editor.undo().expect("undo creation");
        assert!(!undo.restored_sidecar);
        assert!(!sidecar.exists(), "undo of a newly created sidecar removes it");
        assert_eq!(editor.base.rating, Some(3));
        assert!(matches!(
            editor.undo(),
            Err(MetadataEditError::NothingToUndo)
        ));

        let existing = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2"><custom:Keep xmlns:custom="urn:example">yes</custom:Keep></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        fs::write(&sidecar, existing).expect("write existing sidecar");
        let parsed = parse_xmp_bytes(existing).expect("parse").expect("xmp");
        let mut editor = MetadataEditor::new(&photo, Some(&parsed));
        editor.set_rating(4).expect("set rating");
        editor.apply(false).expect("apply over existing");
        assert_ne!(fs::read(&sidecar).expect("read"), existing);
        let undo = editor.undo().expect("undo over existing");
        assert!(undo.restored_sidecar);
        assert_eq!(fs::read(&sidecar).expect("read restored"), existing);
    }

    #[test]
    fn corrupt_sidecar_is_reported_and_never_overwritten() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        fs::write(&photo, b"original-bytes").expect("write original");
        let sidecar = sidecar_path_for(&photo);
        let corrupt = b"<x:xmpmeta><broken";
        fs::write(&sidecar, corrupt).expect("write corrupt sidecar");
        let mut editor = MetadataEditor::new(&photo, Some(&base_xmp()));
        editor.set_rating(5).expect("set rating");
        let error = editor.apply(false).expect_err("corrupt sidecar must error");
        assert!(matches!(error, MetadataEditError::CorruptSidecar { .. }));
        assert_eq!(fs::read(&sidecar).expect("read sidecar"), corrupt);
        assert_eq!(fs::read(&photo).expect("read original"), b"original-bytes");
        assert!(editor.has_pending(), "pending edits survive failed apply");
        assert_eq!(editor.undo_depth(), 0);
    }

    #[test]
    fn pending_changes_block_undo_until_applied_or_discarded() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        fs::write(&photo, b"original").expect("write original");
        let mut editor = MetadataEditor::new(&photo, Some(&base_xmp()));
        editor.set_rating(5).expect("set rating");
        editor.apply(false).expect("apply");
        editor
            .set_text(EditableField::Title, "Changed again")
            .expect("set title");
        assert!(matches!(
            editor.undo(),
            Err(MetadataEditError::PendingChangesBlockUndo)
        ));
        editor.discard();
        assert!(editor.undo().is_ok());
    }
}
