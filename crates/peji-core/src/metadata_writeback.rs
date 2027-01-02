//! Explicit-confirmation metadata writeback into original image files.
//!
//! This is the only module allowed to modify an original image, and it only
//! runs after an explicit `/meta writeback confirm` (or `/meta restore
//! confirm`). It never writes EXIF capture fields: only the managed XMP fields
//! (title, description, author, tags, rating) are merged into the embedded XMP
//! block. The original file is replaced atomically via a same-directory temp
//! file + `fsync` + validation + rename; failures leave the original intact.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image::ImageFormat;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::metadata::{
    extract_embedded_xmp_info, extract_embedded_xmp_xml, parse_xmp_bytes, sidecar_path_for,
};
use crate::metadata_edit::{EditableMetadata, MetadataPatch, merge_sidecar_xmp};

pub const BACKUP_SUFFIX: &str = ".peji-backup";

const JPEG_XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const JPEG_EXTENDED_XMP_PREFIX: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const XMP_PNG_KEYWORD: &[u8] = b"XML:com.adobe.xmp";
const MAX_XMP_BYTES_FOR_CONTAINER: usize = 16 * 1024 * 1024;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Settings under `[metadata]` in the shared `config.toml`.
///
/// ```toml
/// [metadata]
/// backup = true   # default: create <file>.peji-backup before writeback
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WritebackSettings {
    pub backup: bool,
}

impl Default for WritebackSettings {
    fn default() -> Self {
        Self { backup: true }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WritebackConfigFile {
    metadata: WritebackSettings,
}

impl WritebackSettings {
    /// Load `[metadata]` settings from the shared config file. Missing or
    /// empty files use the defaults (backup enabled).
    pub fn load_from(path: &Path) -> Result<Self, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(format!("unable to read '{}': {error}", path.display()));
            }
        };
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let normalized = crate::config::normalize_command_aliases(&text);
        let parsed: WritebackConfigFile = toml::from_str(&normalized)
            .map_err(|error| format!("failed to parse '{}': {error}", path.display()))?;
        Ok(parsed.metadata)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OperationKind {
    Writeback,
    Restore,
    RemoveSidecar,
}

impl OperationKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Writeback => "writeback",
            Self::Restore => "restore",
            Self::RemoveSidecar => "remove sidecar",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritebackFormat {
    Jpeg,
    Png,
    WebP,
}

impl WritebackFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::WebP => "WebP",
        }
    }

    fn image_format(self) -> ImageFormat {
        match self {
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Png => ImageFormat::Png,
            Self::WebP => ImageFormat::WebP,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WritebackStage {
    FormatCheck,
    Plan,
    Read,
    DecodeOriginal,
    Render,
    WriteTemp,
    Fsync,
    ValidateTemp,
    ValidateDecode,
    ValidatePixels,
    ValidateMetadata,
    Backup,
    Rename,
    RemoveSidecar,
    Confirmation,
}

impl WritebackStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::FormatCheck => "format check",
            Self::Plan => "planning",
            Self::Read => "reading file",
            Self::DecodeOriginal => "decoding original image",
            Self::Render => "rendering embedded XMP",
            Self::WriteTemp => "writing temporary file",
            Self::Fsync => "fsync temporary file",
            Self::ValidateTemp => "validating temporary file",
            Self::ValidateDecode => "decoding temporary file",
            Self::ValidatePixels => "pixel hash validation",
            Self::ValidateMetadata => "embedded metadata read-back validation",
            Self::Backup => "creating backup",
            Self::Rename => "atomic rename",
            Self::RemoveSidecar => "removing sidecar",
            Self::Confirmation => "confirmation state",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritebackError {
    pub operation: OperationKind,
    pub stage: WritebackStage,
    pub path: PathBuf,
    pub message: String,
}

impl WritebackError {
    fn new(
        operation: OperationKind,
        stage: WritebackStage,
        path: impl Into<PathBuf>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            operation,
            stage,
            path: path.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for WritebackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} failed at step '{}': {}",
            self.operation.label(),
            self.stage.label(),
            self.message
        )?;
        if !self.path.as_os_str().is_empty() {
            write!(f, " ({})", self.path.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for WritebackError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritebackPlan {
    pub target_path: PathBuf,
    pub sidecar_path: PathBuf,
    pub backup_path: PathBuf,
    pub backup_enabled: bool,
    pub format: WritebackFormat,
    pub fields: EditableMetadata,
    pub embedded_fields: EditableMetadata,
    pub diff: MetadataPatch,
    pub original_size: u64,
}

impl WritebackPlan {
    pub fn summary(&self) -> String {
        let diff = if self.diff.is_empty() {
            "(no editable field changes)".to_string()
        } else {
            self.diff.summary()
        };
        let backup = if self.backup_enabled {
            format!("{} (backup enabled)", self.backup_path.display())
        } else {
            format!("{} (backup disabled by config)", self.backup_path.display())
        };
        format!(
            "Target: {}\nFormat: {}\nSidecar: {}\nBackup: {}\n{}",
            self.target_path.display(),
            self.format.label(),
            self.sidecar_path.display(),
            backup,
            diff
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritebackPreview {
    pub plan: WritebackPlan,
    pub embedded_xmp: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePlan {
    pub target_path: PathBuf,
    pub backup_path: PathBuf,
    pub backup_size: u64,
}

impl RestorePlan {
    pub fn summary(&self) -> String {
        format!(
            "Restore target: {}\nBackup: {} ({} bytes)",
            self.target_path.display(),
            self.backup_path.display(),
            self.backup_size
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarRemovePlan {
    pub target_path: PathBuf,
    pub sidecar_path: PathBuf,
    pub sidecar_size: u64,
}

impl SidecarRemovePlan {
    pub fn summary(&self) -> String {
        format!(
            "Remove sidecar: {} ({} bytes)\nTarget image: {}",
            self.sidecar_path.display(),
            self.sidecar_size,
            self.target_path.display()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingOperation {
    Writeback(Box<WritebackPlan>),
    Restore(RestorePlan),
    RemoveSidecar(SidecarRemovePlan),
}

impl PendingOperation {
    pub fn kind(&self) -> OperationKind {
        match self {
            Self::Writeback(_) => OperationKind::Writeback,
            Self::Restore(_) => OperationKind::Restore,
            Self::RemoveSidecar(_) => OperationKind::RemoveSidecar,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Writeback(plan) => plan.summary(),
            Self::Restore(plan) => plan.summary(),
            Self::RemoveSidecar(plan) => plan.summary(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritebackOutcome {
    pub target_path: PathBuf,
    pub sidecar_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub format: WritebackFormat,
    pub size_before: u64,
    pub size_after: u64,
    pub pixel_hash_before: String,
    pub pixel_hash_after: String,
    pub fields: EditableMetadata,
    pub diff: MetadataPatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub target_path: PathBuf,
    pub backup_path: PathBuf,
    pub size_after: u64,
    pub pixel_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarRemoveOutcome {
    pub sidecar_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationOutcome {
    Writeback(Box<WritebackOutcome>),
    Restore(RestoreOutcome),
    RemoveSidecar(SidecarRemoveOutcome),
}

/// Confirmation state machine for all explicit disk-modifying operations.
/// Requesting never touches disk; only a matching `confirm_*` call executes.
#[derive(Debug, Clone)]
pub struct WritebackManager {
    pending: Option<PendingOperation>,
    backup_enabled: bool,
}

impl WritebackManager {
    pub fn new(backup_enabled: bool) -> Self {
        Self {
            pending: None,
            backup_enabled,
        }
    }

    pub fn backup_enabled(&self) -> bool {
        self.backup_enabled
    }

    /// Update the backup switch at runtime (settings UI writeback).
    pub fn set_backup_enabled(&mut self, enabled: bool) {
        self.backup_enabled = enabled;
    }

    pub fn pending(&self) -> Option<&PendingOperation> {
        self.pending.as_ref()
    }

    pub fn pending_kind(&self) -> Option<OperationKind> {
        self.pending.as_ref().map(PendingOperation::kind)
    }

    pub fn cancel_pending(&mut self) -> Option<OperationKind> {
        self.pending.take().map(|operation| operation.kind())
    }

    pub fn cancel_kind(&mut self, kind: OperationKind) -> bool {
        if self.pending_kind() == Some(kind) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    pub fn request_writeback(&mut self, path: &Path) -> Result<WritebackPlan, WritebackError> {
        let plan = build_writeback_plan(path, self.backup_enabled)?;
        self.pending = Some(PendingOperation::Writeback(Box::new(plan.clone())));
        Ok(plan)
    }

    pub fn preview_writeback(&self, path: &Path) -> Result<WritebackPreview, WritebackError> {
        let plan = build_writeback_plan(path, self.backup_enabled)?;
        let preview = preview_writeback_plan(&plan)?;
        Ok(preview)
    }

    pub fn request_restore(&mut self, path: &Path) -> Result<RestorePlan, WritebackError> {
        let plan = build_restore_plan(path)?;
        self.pending = Some(PendingOperation::Restore(plan.clone()));
        Ok(plan)
    }

    pub fn preview_restore(&self, path: &Path) -> Result<RestorePlan, WritebackError> {
        build_restore_plan(path)
    }

    pub fn request_remove_sidecar(
        &mut self,
        path: &Path,
    ) -> Result<SidecarRemovePlan, WritebackError> {
        let plan = build_remove_sidecar_plan(path)?;
        self.pending = Some(PendingOperation::RemoveSidecar(plan.clone()));
        Ok(plan)
    }

    pub fn preview_remove_sidecar(
        &self,
        path: &Path,
    ) -> Result<SidecarRemovePlan, WritebackError> {
        build_remove_sidecar_plan(path)
    }

    pub fn take_pending_for(
        &mut self,
        kind: OperationKind,
    ) -> Result<PendingOperation, WritebackError> {
        let Some(pending) = self.pending.as_ref() else {
            return Err(WritebackError::new(
                kind,
                WritebackStage::Confirmation,
                PathBuf::new(),
                format!(
                    "no pending /meta {} confirmation; run the request command first",
                    kind.label()
                ),
            ));
        };
        if pending.kind() != kind {
            let actual = pending.kind();
            let path = match pending {
                PendingOperation::Writeback(plan) => plan.target_path.clone(),
                PendingOperation::Restore(plan) => plan.target_path.clone(),
                PendingOperation::RemoveSidecar(plan) => plan.sidecar_path.clone(),
            };
            return Err(WritebackError::new(
                kind,
                WritebackStage::Confirmation,
                path,
                format!(
                    "pending confirmation is for {}, not {}; cancel it or confirm that operation first",
                    actual.label(),
                    kind.label()
                ),
            ));
        }
        Ok(self.pending.take().expect("checked above"))
    }

    pub fn confirm_writeback(&mut self) -> Result<WritebackOutcome, WritebackError> {
        let operation = self.take_pending_for(OperationKind::Writeback)?;
        let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
        match execute_operation_with_rename(operation, &mut rename)? {
            OperationOutcome::Writeback(outcome) => Ok(*outcome),
            _ => unreachable!("operation kind checked"),
        }
    }

    pub fn confirm_restore(&mut self) -> Result<RestoreOutcome, WritebackError> {
        let operation = self.take_pending_for(OperationKind::Restore)?;
        let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
        match execute_operation_with_rename(operation, &mut rename)? {
            OperationOutcome::Restore(outcome) => Ok(outcome),
            _ => unreachable!("operation kind checked"),
        }
    }

    pub fn confirm_remove_sidecar(&mut self) -> Result<SidecarRemoveOutcome, WritebackError> {
        let operation = self.take_pending_for(OperationKind::RemoveSidecar)?;
        let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
        match execute_operation_with_rename(operation, &mut rename)? {
            OperationOutcome::RemoveSidecar(outcome) => Ok(outcome),
            _ => unreachable!("operation kind checked"),
        }
    }

    #[cfg(test)]
    fn confirm_writeback_with_rename<F>(
        &mut self,
        rename: &mut F,
    ) -> Result<WritebackOutcome, WritebackError>
    where
        F: FnMut(&Path, &Path) -> std::io::Result<()>,
    {
        let operation = self.take_pending_for(OperationKind::Writeback)?;
        match execute_operation_with_rename(operation, rename)? {
            OperationOutcome::Writeback(outcome) => Ok(*outcome),
            _ => unreachable!("operation kind checked"),
        }
    }
}

/// Execute a previously requested pending operation (used by the background
/// worker in the UI shell; confirmation must already have been checked).
pub fn execute_operation(
    operation: PendingOperation,
) -> Result<OperationOutcome, WritebackError> {
    let mut rename = |from: &Path, to: &Path| fs::rename(from, to);
    execute_operation_with_rename(operation, &mut rename)
}

fn execute_operation_with_rename<F>(
    operation: PendingOperation,
    rename: &mut F,
) -> Result<OperationOutcome, WritebackError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    match operation {
        PendingOperation::Writeback(plan) => {
            execute_writeback(&plan, rename).map(|outcome| OperationOutcome::Writeback(Box::new(outcome)))
        }
        PendingOperation::Restore(plan) => {
            execute_restore(&plan, rename).map(OperationOutcome::Restore)
        }
        PendingOperation::RemoveSidecar(plan) => {
            execute_remove_sidecar(&plan).map(OperationOutcome::RemoveSidecar)
        }
    }
}

/// Backup file next to the original: `photo.jpg` -> `photo.jpg.peji-backup`.
pub fn backup_path_for(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(BACKUP_SUFFIX);
    PathBuf::from(name)
}

fn build_writeback_plan(
    path: &Path,
    backup_enabled: bool,
) -> Result<WritebackPlan, WritebackError> {
    let operation = OperationKind::Writeback;
    let metadata = fs::metadata(path).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Read,
            path,
            format!("unable to stat target file: {error}"),
        )
    })?;
    let original = fs::read(path).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Read,
            path,
            format!("unable to read target file: {error}"),
        )
    })?;
    let format = detect_writeback_format(path, &original).map_err(|message| {
        WritebackError::new(operation, WritebackStage::FormatCheck, path, message)
    })?;

    let sidecar_path = sidecar_path_for(path);
    let sidecar_bytes = fs::read(&sidecar_path).map_err(|error| {
        let message = if error.kind() == std::io::ErrorKind::NotFound {
            format!(
                "no XMP sidecar at '{}'; run /meta apply before writeback",
                sidecar_path.display()
            )
        } else {
            format!("unable to read sidecar: {error}")
        };
        WritebackError::new(operation, WritebackStage::Plan, &sidecar_path, message)
    })?;
    if sidecar_bytes.len() > MAX_XMP_BYTES_FOR_CONTAINER {
        return Err(WritebackError::new(
            operation,
            WritebackStage::Plan,
            &sidecar_path,
            format!("sidecar is too large ({} bytes)", sidecar_bytes.len()),
        ));
    }
    let sidecar_info = match parse_xmp_bytes(&sidecar_bytes) {
        Ok(Some(info)) => info,
        Ok(None) => {
            return Err(WritebackError::new(
                operation,
                WritebackStage::Plan,
                &sidecar_path,
                "sidecar XMP packet is empty",
            ));
        }
        Err(error) => {
            return Err(WritebackError::new(
                operation,
                WritebackStage::Plan,
                &sidecar_path,
                format!("corrupt sidecar XMP ({error})"),
            ));
        }
    };
    let fields = EditableMetadata::from_xmp(Some(&sidecar_info));
    let embedded_xml = extract_embedded_xmp_xml(path, &original);
    let embedded_fields = match embedded_xml.as_deref() {
        Some(xml) => match parse_xmp_bytes(xml) {
            Ok(Some(info)) => EditableMetadata::from_xmp(Some(&info)),
            Ok(None) => EditableMetadata::default(),
            Err(error) => {
                return Err(WritebackError::new(
                    operation,
                    WritebackStage::Plan,
                    path,
                    format!("existing embedded XMP is malformed ({error}); refusing writeback"),
                ));
            }
        },
        None => EditableMetadata::default(),
    };
    let diff = MetadataPatch::between(&embedded_fields, &fields);
    Ok(WritebackPlan {
        target_path: path.to_path_buf(),
        sidecar_path,
        backup_path: backup_path_for(path),
        backup_enabled,
        format,
        fields,
        embedded_fields,
        diff,
        original_size: metadata.len(),
    })
}

fn preview_writeback_plan(plan: &WritebackPlan) -> Result<WritebackPreview, WritebackError> {
    let operation = OperationKind::Writeback;
    let original = fs::read(&plan.target_path).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Read,
            &plan.target_path,
            error.to_string(),
        )
    })?;
    let embedded_xml = extract_embedded_xmp_xml(&plan.target_path, &original);
    let embedded_xmp = merge_sidecar_xmp(embedded_xml.as_deref(), &plan.fields).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Render,
            &plan.target_path,
            error.to_string(),
        )
    })?;
    Ok(WritebackPreview {
        plan: plan.clone(),
        embedded_xmp,
    })
}

fn build_restore_plan(path: &Path) -> Result<RestorePlan, WritebackError> {
    let operation = OperationKind::Restore;
    let backup_path = backup_path_for(path);
    let metadata = fs::metadata(&backup_path).map_err(|error| {
        let message = if error.kind() == std::io::ErrorKind::NotFound {
            format!("no backup file at '{}'", backup_path.display())
        } else {
            format!("unable to stat backup file: {error}")
        };
        WritebackError::new(operation, WritebackStage::Plan, &backup_path, message)
    })?;
    if !metadata.is_file() {
        return Err(WritebackError::new(
            operation,
            WritebackStage::Plan,
            &backup_path,
            "backup path is not a regular file",
        ));
    }
    if metadata.len() == 0 {
        return Err(WritebackError::new(
            operation,
            WritebackStage::Plan,
            &backup_path,
            "backup file is empty",
        ));
    }
    Ok(RestorePlan {
        target_path: path.to_path_buf(),
        backup_path,
        backup_size: metadata.len(),
    })
}

fn build_remove_sidecar_plan(path: &Path) -> Result<SidecarRemovePlan, WritebackError> {
    let operation = OperationKind::RemoveSidecar;
    let sidecar_path = sidecar_path_for(path);
    let metadata = fs::metadata(&sidecar_path).map_err(|error| {
        let message = if error.kind() == std::io::ErrorKind::NotFound {
            format!("no XMP sidecar at '{}'", sidecar_path.display())
        } else {
            format!("unable to stat sidecar: {error}")
        };
        WritebackError::new(operation, WritebackStage::Plan, &sidecar_path, message)
    })?;
    if !metadata.is_file() {
        return Err(WritebackError::new(
            operation,
            WritebackStage::Plan,
            &sidecar_path,
            "sidecar path is not a regular file",
        ));
    }
    Ok(SidecarRemovePlan {
        target_path: path.to_path_buf(),
        sidecar_path,
        sidecar_size: metadata.len(),
    })
}

fn detect_writeback_format(path: &Path, data: &[u8]) -> Result<WritebackFormat, String> {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(WritebackFormat::Jpeg);
    }
    if data.starts_with(PNG_SIGNATURE) {
        return Ok(WritebackFormat::Png);
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Ok(WritebackFormat::WebP);
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .unwrap_or_default();
    let prefix = String::from_utf8_lossy(&data[..data.len().min(4096)]).to_ascii_lowercase();
    let label = if extension == "svg" || extension == "svgz" || prefix.contains("<svg") {
        "SVG"
    } else if extension == "pdf" || data.windows(5).any(|window| window == b"%PDF-") {
        "PDF"
    } else {
        return Err(
            "Writeback is only supported for JPEG, PNG and WebP files; use the .xmp sidecar instead"
                .to_string(),
        );
    };
    Err(format!(
        "Writeback is not supported for {label} files; use the .xmp sidecar instead"
    ))
}

#[derive(Debug)]
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn unique_temp_path(target: &Path, label: &str) -> PathBuf {
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".{file_name}.peji-{label}-tmp-{}-{id}",
        std::process::id()
    ))
}

fn write_atomic_copy(
    target: &Path,
    bytes: &[u8],
    permissions: Option<&fs::Permissions>,
) -> Result<(), String> {
    let temp_path = unique_temp_path(target, "atomic");
    let mut guard = TempFileGuard::new(temp_path.clone());
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| format!("open temporary file: {error}"))?;
    file.write_all(bytes)
        .map_err(|error| format!("write temporary file: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("fsync temporary file: {error}"))?;
    drop(file);
    if let Some(permissions) = permissions {
        fs::set_permissions(&temp_path, permissions.clone())
            .map_err(|error| format!("set permissions on temporary file: {error}"))?;
    }
    fs::rename(&temp_path, target).map_err(|error| format!("rename: {error}"))?;
    guard.disarm();
    Ok(())
}

fn execute_writeback<F>(
    plan: &WritebackPlan,
    rename: &mut F,
) -> Result<WritebackOutcome, WritebackError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let operation = OperationKind::Writeback;
    let target = &plan.target_path;
    let original_bytes = fs::read(target).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Read,
            target,
            format!("read original: {error}"),
        )
    })?;
    let metadata = fs::metadata(target).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Read,
            target,
            format!("stat original: {error}"),
        )
    })?;
    let permissions = metadata.permissions();
    let size_before = original_bytes.len() as u64;
    let pixel_hash_before = pixel_hash(&original_bytes, plan.format).map_err(|message| {
        WritebackError::new(operation, WritebackStage::DecodeOriginal, target, message)
    })?;

    let embedded_xml = extract_embedded_xmp_xml(target, &original_bytes);
    let xmp = merge_sidecar_xmp(embedded_xml.as_deref(), &plan.fields).map_err(|error| {
        WritebackError::new(operation, WritebackStage::Render, target, error.to_string())
    })?;
    if xmp.len() > MAX_XMP_BYTES_FOR_CONTAINER {
        return Err(WritebackError::new(
            operation,
            WritebackStage::Render,
            target,
            format!("embedded XMP is too large ({} bytes)", xmp.len()),
        ));
    }
    let new_bytes = render_embedded_xmp(plan.format, &original_bytes, xmp.as_bytes()).map_err(
        |message| WritebackError::new(operation, WritebackStage::Render, target, message),
    )?;

    let temp_path = unique_temp_path(target, "writeback");
    let mut temp_guard = TempFileGuard::new(temp_path.clone());
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| {
            WritebackError::new(
                operation,
                WritebackStage::WriteTemp,
                target,
                format!("open temporary file: {error}"),
            )
        })?;
    file.write_all(&new_bytes).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::WriteTemp,
            target,
            format!("write temporary file: {error}"),
        )
    })?;
    file.sync_all().map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Fsync,
            target,
            format!("fsync temporary file: {error}"),
        )
    })?;
    drop(file);
    fs::set_permissions(&temp_path, permissions.clone()).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::WriteTemp,
            target,
            format!("set permissions on temporary file: {error}"),
        )
    })?;

    // Validate the temporary file from disk before touching the original.
    let temp_bytes = fs::read(&temp_path).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::ValidateTemp,
            target,
            format!("read back temporary file: {error}"),
        )
    })?;
    let pixel_hash_after = pixel_hash(&temp_bytes, plan.format).map_err(|message| {
        WritebackError::new(operation, WritebackStage::ValidateDecode, target, message)
    })?;
    if pixel_hash_after != pixel_hash_before {
        return Err(WritebackError::new(
            operation,
            WritebackStage::ValidatePixels,
            target,
            format!(
                "decoded pixel hash mismatch after metadata write (before {pixel_hash_before}, after {pixel_hash_after})"
            ),
        ));
    }
    let readback = extract_embedded_xmp_info(target, &temp_bytes);
    let readback_fields = EditableMetadata::from_xmp(readback.as_ref());
    if readback_fields != plan.fields {
        return Err(WritebackError::new(
            operation,
            WritebackStage::ValidateMetadata,
            target,
            format!(
                "embedded XMP read-back mismatch (expected {:?}, got {:?})",
                plan.fields, readback_fields
            ),
        ));
    }

    let backup_path = if plan.backup_enabled {
        let backup = backup_path_for(target);
        write_atomic_copy(&backup, &original_bytes, Some(&permissions)).map_err(|message| {
            WritebackError::new(operation, WritebackStage::Backup, &backup, message)
        })?;
        Some(backup)
    } else {
        None
    };

    rename(&temp_path, target).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Rename,
            target,
            format!("atomic rename failed: {error}"),
        )
    })?;
    temp_guard.disarm();

    Ok(WritebackOutcome {
        target_path: target.clone(),
        sidecar_path: plan.sidecar_path.clone(),
        backup_path,
        format: plan.format,
        size_before,
        size_after: new_bytes.len() as u64,
        pixel_hash_before,
        pixel_hash_after,
        fields: plan.fields.clone(),
        diff: plan.diff.clone(),
    })
}

fn execute_restore<F>(plan: &RestorePlan, rename: &mut F) -> Result<RestoreOutcome, WritebackError>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let operation = OperationKind::Restore;
    let target = &plan.target_path;
    let backup_bytes = fs::read(&plan.backup_path).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Read,
            &plan.backup_path,
            format!("read backup: {error}"),
        )
    })?;
    let format = detect_writeback_format(target, &backup_bytes).map_err(|message| {
        WritebackError::new(
            operation,
            WritebackStage::FormatCheck,
            &plan.backup_path,
            message,
        )
    })?;
    let backup_hash = pixel_hash(&backup_bytes, format).map_err(|message| {
        WritebackError::new(
            operation,
            WritebackStage::DecodeOriginal,
            &plan.backup_path,
            message,
        )
    })?;
    let permissions = fs::metadata(target)
        .ok()
        .map(|metadata| metadata.permissions())
        .or_else(|| {
            fs::metadata(&plan.backup_path)
                .ok()
                .map(|metadata| metadata.permissions())
        });

    let temp_path = unique_temp_path(target, "restore");
    let mut temp_guard = TempFileGuard::new(temp_path.clone());
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| {
            WritebackError::new(
                operation,
                WritebackStage::WriteTemp,
                target,
                format!("open temporary file: {error}"),
            )
        })?;
    file.write_all(&backup_bytes).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::WriteTemp,
            target,
            format!("write temporary file: {error}"),
        )
    })?;
    file.sync_all().map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Fsync,
            target,
            format!("fsync temporary file: {error}"),
        )
    })?;
    drop(file);
    if let Some(permissions) = permissions {
        fs::set_permissions(&temp_path, permissions).map_err(|error| {
            WritebackError::new(
                operation,
                WritebackStage::WriteTemp,
                target,
                format!("set permissions on temporary file: {error}"),
            )
        })?;
    }
    let temp_bytes = fs::read(&temp_path).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::ValidateTemp,
            target,
            format!("read back temporary file: {error}"),
        )
    })?;
    let temp_hash = pixel_hash(&temp_bytes, format).map_err(|message| {
        WritebackError::new(operation, WritebackStage::ValidateDecode, target, message)
    })?;
    if temp_hash != backup_hash {
        return Err(WritebackError::new(
            operation,
            WritebackStage::ValidatePixels,
            target,
            format!(
                "restored temporary pixel hash mismatch (backup {backup_hash}, temp {temp_hash})"
            ),
        ));
    }
    rename(&temp_path, target).map_err(|error| {
        WritebackError::new(
            operation,
            WritebackStage::Rename,
            target,
            format!("atomic rename failed: {error}"),
        )
    })?;
    temp_guard.disarm();
    Ok(RestoreOutcome {
        target_path: target.clone(),
        backup_path: plan.backup_path.clone(),
        size_after: temp_bytes.len() as u64,
        pixel_hash: temp_hash,
    })
}

fn execute_remove_sidecar(
    plan: &SidecarRemovePlan,
) -> Result<SidecarRemoveOutcome, WritebackError> {
    fs::remove_file(&plan.sidecar_path).map_err(|error| {
        WritebackError::new(
            OperationKind::RemoveSidecar,
            WritebackStage::RemoveSidecar,
            &plan.sidecar_path,
            format!("remove sidecar failed: {error}"),
        )
    })?;
    Ok(SidecarRemoveOutcome {
        sidecar_path: plan.sidecar_path.clone(),
    })
}

/// SHA-256 over decoded RGBA8 pixels plus dimensions. Comparing this before
/// and after writeback proves the image content is pixel-identical.
pub fn pixel_hash(data: &[u8], format: WritebackFormat) -> Result<String, String> {
    let decoded = image::load_from_memory_with_format(data, format.image_format())
        .map_err(|error| format!("image decode failed: {error}"))?;
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut hasher = Sha256::new();
    hasher.update(width.to_le_bytes());
    hasher.update(height.to_le_bytes());
    hasher.update(rgba.as_raw());
    let digest = hasher.finalize();
    let mut hash = String::with_capacity(64);
    for byte in digest {
        hash.push_str(&format!("{byte:02x}"));
    }
    Ok(hash)
}

fn render_embedded_xmp(
    format: WritebackFormat,
    original: &[u8],
    xmp: &[u8],
) -> Result<Vec<u8>, String> {
    match format {
        WritebackFormat::Jpeg => render_jpeg_with_xmp(original, xmp),
        WritebackFormat::Png => render_png_with_xmp(original, xmp),
        WritebackFormat::WebP => render_webp_with_xmp(original, xmp),
    }
}

fn render_jpeg_with_xmp(data: &[u8], xmp: &[u8]) -> Result<Vec<u8>, String> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return Err("not a JPEG file (missing SOI marker)".to_string());
    }
    let payload_len = JPEG_XMP_PREFIX
        .len()
        .checked_add(xmp.len())
        .ok_or_else(|| "JPEG XMP payload length overflow".to_string())?;
    let segment_len = payload_len
        .checked_add(2)
        .ok_or_else(|| "JPEG XMP segment length overflow".to_string())?;
    if segment_len > u16::MAX as usize {
        return Err(format!(
            "embedded XMP is too large for a single JPEG APP1 segment ({} bytes, max 65533)",
            payload_len
        ));
    }
    let mut new_segment = Vec::with_capacity(segment_len + 2);
    new_segment.extend_from_slice(&[0xFF, 0xE1]);
    new_segment.extend_from_slice(&(segment_len as u16).to_be_bytes());
    new_segment.extend_from_slice(JPEG_XMP_PREFIX);
    new_segment.extend_from_slice(xmp);

    let mut segments: Vec<(u8, usize, usize)> = Vec::new();
    let mut first_xmp_index = None;
    let mut offset = 2usize;
    let rest_start;
    loop {
        if offset + 2 > data.len() {
            return Err("truncated JPEG before SOS/EOI".to_string());
        }
        if data[offset] != 0xFF {
            return Err(format!("malformed JPEG marker at byte {offset}"));
        }
        let segment_start = offset;
        while offset < data.len() && data[offset] == 0xFF {
            offset += 1;
        }
        if offset >= data.len() {
            return Err("truncated JPEG marker".to_string());
        }
        let marker = data[offset];
        offset += 1;
        if marker == 0xD9 || marker == 0xDA {
            rest_start = segment_start;
            break;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            segments.push((marker, segment_start, offset));
            continue;
        }
        if offset + 2 > data.len() {
            return Err("truncated JPEG segment length".to_string());
        }
        let length = u16::from_be_bytes([data[offset], data[offset + 1]]) as usize;
        if length < 2 {
            return Err("invalid JPEG segment length".to_string());
        }
        let content_start = offset + 2;
        let segment_end = offset
            .checked_add(length)
            .ok_or_else(|| "JPEG segment length overflow".to_string())?;
        if segment_end > data.len() {
            return Err("truncated JPEG segment body".to_string());
        }
        let content = &data[content_start..segment_end];
        let is_xmp = marker == 0xE1
            && (content.starts_with(JPEG_XMP_PREFIX)
                || content.starts_with(JPEG_EXTENDED_XMP_PREFIX));
        offset = segment_end;
        if is_xmp {
            if first_xmp_index.is_none() {
                first_xmp_index = Some(segments.len());
            }
            continue;
        }
        segments.push((marker, segment_start, offset));
    }

    let insertion_index = first_xmp_index
        .unwrap_or_else(|| {
            segments
                .iter()
                .take_while(|(marker, _, _)| *marker == 0xE0)
                .count()
        })
        .min(segments.len());
    let mut out = Vec::with_capacity(data.len() + new_segment.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    for (index, (_, start, end)) in segments.iter().enumerate() {
        if index == insertion_index {
            out.extend_from_slice(&new_segment);
        }
        out.extend_from_slice(&data[*start..*end]);
    }
    if insertion_index == segments.len() {
        out.extend_from_slice(&new_segment);
    }
    out.extend_from_slice(&data[rest_start..]);
    Ok(out)
}

fn is_png_xmp_chunk(kind: &[u8], content: &[u8]) -> bool {
    if kind != b"iTXt" && kind != b"tEXt" && kind != b"zTXt" {
        return false;
    }
    content
        .iter()
        .position(|&byte| byte == 0)
        .is_some_and(|end| &content[..end] == XMP_PNG_KEYWORD)
}

fn render_png_with_xmp(data: &[u8], xmp: &[u8]) -> Result<Vec<u8>, String> {
    if !data.starts_with(PNG_SIGNATURE) {
        return Err("not a PNG file (missing signature)".to_string());
    }
    let mut itxt = Vec::with_capacity(XMP_PNG_KEYWORD.len() + 5 + xmp.len());
    itxt.extend_from_slice(XMP_PNG_KEYWORD);
    itxt.extend_from_slice(&[0, 0, 0, 0, 0]); // keyword NUL, flag, method, lang NUL, translated NUL
    itxt.extend_from_slice(xmp);
    let xmp_chunk = png_chunk(b"iTXt", &itxt)?;

    let mut out = Vec::with_capacity(data.len() + xmp_chunk.len());
    out.extend_from_slice(PNG_SIGNATURE);
    let mut offset = 8usize;
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    let mut inserted = false;
    while offset + 12 <= data.len() {
        let length = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        let kind = &data[offset + 4..offset + 8];
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(length)
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        let chunk_end = data_end
            .checked_add(4)
            .ok_or_else(|| "PNG chunk length overflow".to_string())?;
        if chunk_end > data.len() {
            return Err("truncated PNG chunk".to_string());
        }
        let content = &data[data_start..data_end];
        if is_png_xmp_chunk(kind, content) {
            offset = chunk_end;
            continue;
        }
        out.extend_from_slice(&data[offset..chunk_end]);
        if kind == b"IHDR" {
            if !saw_ihdr && !inserted {
                out.extend_from_slice(&xmp_chunk);
                inserted = true;
            }
            saw_ihdr = true;
        }
        if kind == b"IEND" {
            saw_iend = true;
            break;
        }
        offset = chunk_end;
    }
    if !saw_ihdr || !saw_iend || !inserted {
        return Err("malformed PNG (missing IHDR/IEND)".to_string());
    }
    Ok(out)
}

fn png_chunk(kind: &[u8; 4], content: &[u8]) -> Result<Vec<u8>, String> {
    let length =
        u32::try_from(content.len()).map_err(|_| "PNG chunk is too large".to_string())?;
    let mut crc_input = Vec::with_capacity(4 + content.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(content);
    let crc = crc32(&crc_input);
    let mut chunk = Vec::with_capacity(12 + content.len());
    chunk.extend_from_slice(&length.to_be_bytes());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(content);
    chunk.extend_from_slice(&crc.to_be_bytes());
    Ok(chunk)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

#[derive(Debug)]
struct WebpChunkSpan {
    id: [u8; 4],
    data_start: usize,
    data_end: usize,
    raw_start: usize,
    raw_end: usize,
}

fn parse_webp_chunks(data: &[u8]) -> Result<Vec<WebpChunkSpan>, String> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("not a WebP file (missing RIFF/WEBP header)".to_string());
    }
    let mut chunks = Vec::new();
    let mut offset = 12usize;
    while offset < data.len() {
        if offset + 8 > data.len() {
            return Err("truncated WebP chunk header".to_string());
        }
        let id: [u8; 4] = data[offset..offset + 4]
            .try_into()
            .map_err(|_| "invalid WebP chunk id".to_string())?;
        let size = u32::from_le_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(size)
            .ok_or_else(|| "WebP chunk size overflow".to_string())?;
        if data_end > data.len() {
            return Err("truncated WebP chunk body".to_string());
        }
        let raw_end = data_end
            .checked_add(size & 1)
            .ok_or_else(|| "WebP chunk padding overflow".to_string())?;
        if raw_end > data.len() {
            return Err("truncated WebP chunk padding".to_string());
        }
        chunks.push(WebpChunkSpan {
            id,
            data_start,
            data_end,
            raw_start: offset,
            raw_end,
        });
        offset = raw_end;
    }
    Ok(chunks)
}

fn webp_chunk(id: &[u8; 4], content: &[u8]) -> Result<Vec<u8>, String> {
    let size = u32::try_from(content.len()).map_err(|_| "WebP chunk is too large".to_string())?;
    let mut out = Vec::with_capacity(8 + content.len() + (content.len() & 1));
    out.extend_from_slice(id);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(content);
    if content.len() % 2 == 1 {
        out.push(0);
    }
    Ok(out)
}

fn vp8l_has_alpha(data: &[u8]) -> bool {
    matches!(data.get(..5), Some([0x2F, _, _, _, last]) if last & 0x10 != 0)
}

fn render_webp_with_xmp(data: &[u8], xmp: &[u8]) -> Result<Vec<u8>, String> {
    let chunks = parse_webp_chunks(data)?;
    let has_vp8x = chunks.iter().any(|chunk| chunk.id == *b"VP8X");
    let mut new_chunks: Vec<Vec<u8>> = Vec::new();
    if !has_vp8x {
        let size = imagesize::blob_size(data)
            .map_err(|error| format!("cannot determine WebP dimensions: {error}"))?;
        let width = u32::try_from(size.width)
            .map_err(|_| "WebP width is too large for VP8X".to_string())?;
        let height = u32::try_from(size.height)
            .map_err(|_| "WebP height is too large for VP8X".to_string())?;
        if width == 0 || height == 0 || width > 16_777_216 || height > 16_777_216 {
            return Err("WebP dimensions are invalid for VP8X".to_string());
        }
        let mut flags = 0x04u8; // XMP
        if chunks.iter().any(|chunk| chunk.id == *b"ICCP") {
            flags |= 0x20;
        }
        if chunks.iter().any(|chunk| {
            chunk.id == *b"ALPH"
                || (chunk.id == *b"VP8L" && vp8l_has_alpha(&data[chunk.data_start..chunk.data_end]))
        }) {
            flags |= 0x10;
        }
        if chunks.iter().any(|chunk| chunk.id == *b"EXIF") {
            flags |= 0x08;
        }
        if chunks
            .iter()
            .any(|chunk| chunk.id == *b"ANIM" || chunk.id == *b"ANMF")
        {
            flags |= 0x02;
        }
        let mut payload = Vec::with_capacity(10);
        payload.push(flags);
        payload.extend_from_slice(&[0, 0, 0]);
        let width_minus_one = width - 1;
        let height_minus_one = height - 1;
        payload.extend_from_slice(&[
            width_minus_one as u8,
            (width_minus_one >> 8) as u8,
            (width_minus_one >> 16) as u8,
        ]);
        payload.extend_from_slice(&[
            height_minus_one as u8,
            (height_minus_one >> 8) as u8,
            (height_minus_one >> 16) as u8,
        ]);
        new_chunks.push(webp_chunk(b"VP8X", &payload)?);
    }

    for chunk in chunks {
        if chunk.id == *b"XMP " {
            continue;
        }
        if chunk.id == *b"VP8X" {
            if chunk.data_end - chunk.data_start != 10 {
                return Err("malformed WebP VP8X chunk length".to_string());
            }
            let mut raw = data[chunk.raw_start..chunk.raw_end].to_vec();
            raw[8] |= 0x04; // XMP present flag
            new_chunks.push(raw);
        } else {
            new_chunks.push(data[chunk.raw_start..chunk.raw_end].to_vec());
        }
    }
    new_chunks.push(webp_chunk(b"XMP ", xmp)?);

    let total_chunk_bytes: usize = new_chunks.iter().map(Vec::len).sum();
    let riff_size = u32::try_from(total_chunk_bytes + 4)
        .map_err(|_| "WebP RIFF size overflow".to_string())?;
    let mut out = Vec::with_capacity(8 + total_chunk_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    for chunk in new_chunks {
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-writeback-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn join(&self, name: &str) -> PathBuf {
            self.path.join(name)
        }

        fn entries(&self) -> Vec<String> {
            fs::read_dir(&self.path)
                .expect("read temp dir")
                .map(|entry| {
                    entry
                        .expect("entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_image(format: WritebackFormat) -> Vec<u8> {
        let image = image::RgbImage::from_fn(16, 12, |x, y| {
            image::Rgb([
                (x * 13 % 256) as u8,
                (y * 17 % 256) as u8,
                ((x + y) * 7 % 256) as u8,
            ])
        });
        let mut cursor = std::io::Cursor::new(Vec::new());
        let image_format = match format {
            WritebackFormat::Jpeg => ImageFormat::Jpeg,
            WritebackFormat::Png => ImageFormat::Png,
            WritebackFormat::WebP => ImageFormat::WebP,
        };
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut cursor, image_format)
            .expect("encode test image");
        cursor.into_inner()
    }

    fn field_values() -> EditableMetadata {
        EditableMetadata {
            title: Some("Writeback Title".to_string()),
            description: Some("Writeback Description".to_string()),
            author: Some("Tester".to_string()),
            tags: vec!["tag-one".to_string(), "tag-two".to_string()],
            rating: Some(5),
        }
    }

    fn write_sidecar(path: &Path, fields: &EditableMetadata) {
        let content = merge_sidecar_xmp(None, fields).expect("sidecar content");
        fs::write(sidecar_path_for(path), content).expect("write sidecar");
    }

    fn embedded_fields(path: &Path) -> EditableMetadata {
        let bytes = fs::read(path).expect("read image");
        EditableMetadata::from_xmp(extract_embedded_xmp_info(path, &bytes).as_ref())
    }

    #[test]
    fn jpeg_png_webp_embed_xmp_insert_and_replace() {
        for format in [
            WritebackFormat::Jpeg,
            WritebackFormat::Png,
            WritebackFormat::WebP,
        ] {
            let original = sample_image(format);
            let original_hash = pixel_hash(&original, format).expect("hash original");
            let first_fields = EditableMetadata {
                title: Some("First".to_string()),
                rating: Some(3),
                ..EditableMetadata::default()
            };
            let first_xmp = merge_sidecar_xmp(None, &first_fields).expect("first xmp");
            let inserted =
                render_embedded_xmp(format, &original, first_xmp.as_bytes()).expect("insert XMP");
            assert_eq!(
                pixel_hash(&inserted, format).expect("hash inserted"),
                original_hash,
                "{} insert changed pixels",
                format.label()
            );
            let parsed = EditableMetadata::from_xmp(
                extract_embedded_xmp_info(Path::new("test.img"), &inserted).as_ref(),
            );
            assert_eq!(parsed, first_fields, "{} inserted XMP mismatch", format.label());

            let second_fields = field_values();
            let second_xmp = merge_sidecar_xmp(None, &second_fields).expect("second xmp");
            let replaced = render_embedded_xmp(format, &inserted, second_xmp.as_bytes())
                .expect("replace XMP");
            let replaced_parsed = EditableMetadata::from_xmp(
                extract_embedded_xmp_info(Path::new("test.img"), &replaced).as_ref(),
            );
            assert_eq!(
                replaced_parsed,
                second_fields,
                "{} replaced XMP mismatch",
                format.label()
            );
            assert_eq!(
                pixel_hash(&replaced, format).expect("hash replaced"),
                original_hash,
                "{} replace changed pixels",
                format.label()
            );
            let replaced_text = String::from_utf8_lossy(&replaced);
            assert!(
                !replaced_text.contains(">First<"),
                "{} old XMP field remained after replacement",
                format.label()
            );
        }
    }

    #[test]
    fn confirmation_state_machine_requires_explicit_confirm_or_cancel() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        let original = sample_image(WritebackFormat::Jpeg);
        fs::write(&photo, &original).expect("write photo");
        write_sidecar(&photo, &field_values());
        let mut manager = WritebackManager::new(true);

        let plan = manager.request_writeback(&photo).expect("request writeback");
        assert_eq!(manager.pending_kind(), Some(OperationKind::Writeback));
        assert_eq!(plan.target_path, photo);
        assert!(plan.diff.rating.is_some());
        assert_eq!(fs::read(&photo).expect("unchanged"), original);
        assert!(!backup_path_for(&photo).exists());

        assert!(manager.cancel_kind(OperationKind::Writeback));
        assert_eq!(manager.pending_kind(), None);
        assert!(matches!(
            manager.confirm_writeback(),
            Err(WritebackError {
                stage: WritebackStage::Confirmation,
                ..
            })
        ));
        assert_eq!(fs::read(&photo).expect("unchanged after cancel"), original);

        manager.request_writeback(&photo).expect("request again");
        let outcome = manager.confirm_writeback().expect("confirm writeback");
        assert!(outcome.pixel_hash_before == outcome.pixel_hash_after);
        assert!(backup_path_for(&photo).exists());
        assert_eq!(embedded_fields(&photo), field_values());
        assert_ne!(fs::read(&photo).expect("changed"), original);

        let restore_plan = manager.request_restore(&photo).expect("request restore");
        assert_eq!(restore_plan.backup_size, original.len() as u64);
        assert!(manager.cancel_kind(OperationKind::Restore));
        manager.request_restore(&photo).expect("request restore 2");
        let restore = manager.confirm_restore().expect("confirm restore");
        assert_eq!(restore.size_after, original.len() as u64);
        assert_eq!(fs::read(&photo).expect("restored"), original);
    }

    #[test]
    fn simulated_rename_failure_rolls_back_and_removes_temp_file() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        let original = sample_image(WritebackFormat::Jpeg);
        fs::write(&photo, &original).expect("write photo");
        write_sidecar(&photo, &field_values());
        let mut manager = WritebackManager::new(true);
        manager.request_writeback(&photo).expect("request");

        let error = manager
            .confirm_writeback_with_rename(&mut |_from, _to| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated rename failure",
                ))
            })
            .expect_err("rename must fail");
        assert_eq!(error.stage, WritebackStage::Rename);
        assert!(error.to_string().contains("simulated rename failure"));
        assert_eq!(fs::read(&photo).expect("original intact"), original);
        let entries = dir.entries();
        assert!(
            entries.iter().all(|name| !name.contains(".peji-writeback-tmp-")),
            "temporary writeback file leaked: {entries:?}"
        );
        assert!(manager.pending().is_none(), "confirmation consumed");
    }

    #[test]
    fn backup_generation_restore_and_backup_disabled_config() {
        let dir = TempDir::new();
        let photo = dir.join("photo.png");
        let original = sample_image(WritebackFormat::Png);
        fs::write(&photo, &original).expect("write photo");
        write_sidecar(&photo, &field_values());

        let mut manager = WritebackManager::new(true);
        manager.request_writeback(&photo).expect("request");
        let outcome = manager.confirm_writeback().expect("confirm");
        let backup = backup_path_for(&photo);
        assert_eq!(outcome.backup_path.as_deref(), Some(backup.as_path()));
        assert_eq!(fs::read(&backup).expect("read backup"), original);
        assert_ne!(fs::read(&photo).expect("written photo"), original);

        manager.request_restore(&photo).expect("request restore");
        let restored = manager.confirm_restore().expect("confirm restore");
        assert_eq!(restored.backup_path, backup);
        assert_eq!(fs::read(&photo).expect("restored photo"), original);
        assert_eq!(
            pixel_hash(&fs::read(&photo).expect("read"), WritebackFormat::Png).expect("hash"),
            pixel_hash(&original, WritebackFormat::Png).expect("hash original")
        );

        let photo_no_backup = dir.join("photo_no_backup.webp");
        let webp_original = sample_image(WritebackFormat::WebP);
        fs::write(&photo_no_backup, &webp_original).expect("write webp");
        write_sidecar(&photo_no_backup, &field_values());
        let mut manager = WritebackManager::new(false);
        manager
            .request_writeback(&photo_no_backup)
            .expect("request no backup");
        let outcome = manager.confirm_writeback().expect("confirm no backup");
        assert!(outcome.backup_path.is_none());
        assert!(!backup_path_for(&photo_no_backup).exists());
        assert_ne!(
            fs::read(&photo_no_backup).expect("webp changed"),
            webp_original
        );
        assert!(
            matches!(
                manager.request_restore(&photo_no_backup),
                Err(WritebackError { .. })
            )
        );
    }

    #[test]
    fn sidecar_remove_confirmation_flow_and_svg_writeback_rejected() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        let original = sample_image(WritebackFormat::Jpeg);
        fs::write(&photo, &original).expect("write photo");
        write_sidecar(&photo, &field_values());
        let sidecar = sidecar_path_for(&photo);
        let mut manager = WritebackManager::new(true);

        manager.request_remove_sidecar(&photo).expect("request remove");
        assert!(manager.cancel_kind(OperationKind::RemoveSidecar));
        assert!(sidecar.exists());
        manager.request_remove_sidecar(&photo).expect("request remove 2");
        manager
            .confirm_remove_sidecar()
            .expect("confirm remove sidecar");
        assert!(!sidecar.exists());
        assert_eq!(fs::read(&photo).expect("image untouched"), original);

        let svg = dir.join("demo.svg");
        fs::write(
            &svg,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#,
        )
        .expect("write svg");
        let error = manager.request_writeback(&svg).expect_err("svg rejected");
        assert_eq!(error.stage, WritebackStage::FormatCheck);
        let message = error.to_string();
        assert!(message.contains("SVG"), "{message}");
        assert!(message.contains("sidecar"), "{message}");
        assert_eq!(manager.pending_kind(), None);

        let pdf = dir.join("demo.pdf");
        fs::write(&pdf, b"%PDF-1.7\n%%EOF").expect("write pdf");
        let error = manager.request_writeback(&pdf).expect_err("pdf rejected");
        assert_eq!(error.stage, WritebackStage::FormatCheck);
        assert!(error.to_string().contains("PDF"));
    }

    #[test]
    fn pixel_hash_detects_changed_pixels_and_writeback_preserves_metadata_only() {
        let dir = TempDir::new();
        let photo = dir.join("photo.jpg");
        let original = sample_image(WritebackFormat::Jpeg);
        let hash_before = pixel_hash(&original, WritebackFormat::Jpeg).expect("hash");
        assert_eq!(hash_before.len(), 64);

        let mut other = image::load_from_memory_with_format(&original, ImageFormat::Jpeg)
            .expect("decode")
            .to_rgba8();
        other.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
        let mut cursor = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(other)
            .write_to(&mut cursor, ImageFormat::Jpeg)
            .expect("encode changed");
        let hash_changed =
            pixel_hash(cursor.get_ref(), WritebackFormat::Jpeg).expect("hash changed");
        assert_ne!(hash_before, hash_changed);

        fs::write(&photo, &original).expect("write photo");
        write_sidecar(&photo, &field_values());
        let mut manager = WritebackManager::new(true);
        manager.request_writeback(&photo).expect("request");
        let outcome = manager.confirm_writeback().expect("confirm");
        assert_eq!(outcome.pixel_hash_before, hash_before);
        assert_eq!(outcome.pixel_hash_after, hash_before);
        assert_eq!(outcome.pixel_hash_before, outcome.pixel_hash_after);
        assert_eq!(
            pixel_hash(
                &fs::read(&photo).expect("read written"),
                WritebackFormat::Jpeg
            )
            .expect("hash written"),
            hash_before
        );
    }

    #[test]
    fn writeback_settings_default_backup_and_can_disable_via_config() {
        let dir = TempDir::new();
        let config = dir.join("config.toml");
        let default = WritebackSettings::load_from(&config).expect("missing config default");
        assert!(default.backup);

        fs::write(&config, "[metadata]\nbackup = false\n").expect("write config");
        let loaded = WritebackSettings::load_from(&config).expect("load config");
        assert!(!loaded.backup);

        fs::write(&config, "[ocr]\nenabled = false\n").expect("write ocr-only config");
        let loaded = WritebackSettings::load_from(&config).expect("load ocr config");
        assert!(loaded.backup);
    }

    #[test]
    fn dry_run_preview_does_not_touch_disk() {
        let dir = TempDir::new();
        let photo = dir.join("photo.png");
        let original = sample_image(WritebackFormat::Png);
        fs::write(&photo, &original).expect("write photo");
        write_sidecar(&photo, &field_values());
        let manager = WritebackManager::new(true);
        let preview = manager.preview_writeback(&photo).expect("preview");
        assert!(preview.embedded_xmp.contains("Writeback Title"));
        assert!(preview.plan.diff.rating.is_some());
        assert_eq!(fs::read(&photo).expect("unchanged"), original);
        assert!(!backup_path_for(&photo).exists());
        assert!(manager.pending().is_none());
    }
}
