//! Stateful OCR scheme manager: settings persistence, directory probing,
//! background downloads, status listing and `/ocr` command execution.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use crate::command::OcrCommand;

use super::{
    DEFAULT_OCR_CONFIDENCE_THRESHOLD, OcrBackend, OcrDownloadProgress, OcrError, OcrImageRegion,
    OcrPageProgress, OcrPlan, OcrPlanStatus, OcrRegistry, OcrSettings, PpOcrBackend,
    determine_plan_status,
    download::download_and_install_plan_cancellable,
    page::{OcrLineBox, recognize_page_with},
    plan_directory,
    ppocr::DetectionBox,
    storage::format_size,
};

/// Filesystem locations used by OCR. Constructed in the platform module so
/// OS-specific config directory rules stay isolated there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrPaths {
    /// Shared Peji config file (e.g. `.../peji/config.toml`).
    pub config_file: PathBuf,
    /// Root for model directories: `<models_root>/<scheme id>/`.
    pub models_root: PathBuf,
}

/// One row returned by `/ocr list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrPlanListing {
    pub plan: OcrPlan,
    pub status: OcrPlanStatus,
    pub last_error: Option<String>,
    pub installed: bool,
    pub current: bool,
}

/// Result of `/ocr use <scheme>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OcrUseOutcome {
    Selected { plan_id: String, plan_name: String },
    DownloadStarted { plan_id: String, plan_name: String },
    AlreadyDownloading { plan_id: String, plan_name: String },
}

impl OcrUseOutcome {
    pub fn plan_id(&self) -> &str {
        match self {
            Self::Selected { plan_id, .. }
            | Self::DownloadStarted { plan_id, .. }
            | Self::AlreadyDownloading { plan_id, .. } => plan_id,
        }
    }

    pub fn plan_name(&self) -> &str {
        match self {
            Self::Selected { plan_name, .. }
            | Self::DownloadStarted { plan_name, .. }
            | Self::AlreadyDownloading { plan_name, .. } => plan_name,
        }
    }
}

struct OcrState {
    settings: OcrSettings,
    pending_current: Option<String>,
    active_downloads: HashMap<String, OcrDownloadProgress>,
    cancel_requests: HashSet<String>,
    last_errors: HashMap<String, String>,
    config_error: Option<String>,
}

/// Result of one OCR request, including wall-clock timing for status output.
#[derive(Debug, Clone)]
pub struct OcrRecognition {
    pub spans: Vec<core_types::TextSpan>,
    pub elapsed_ms: f64,
}

struct OcrServiceInner {
    paths: OcrPaths,
    registry: OcrRegistry,
    state: Mutex<OcrState>,
    backends: Mutex<HashMap<String, Arc<PpOcrBackend>>>,
    condvar: Condvar,
    #[cfg(test)]
    probe_count: std::sync::atomic::AtomicUsize,
}

/// Cloneable handle to OCR settings, scheme registry and background downloads.
///
/// Creating the service only reads the config file. Model directories are not
/// touched while `ocr.enabled` is false, and every probing entry point returns
/// [`OcrError::Disabled`] before accessing the filesystem.
#[derive(Clone)]
pub struct OcrService {
    inner: Arc<OcrServiceInner>,
}

impl OcrService {
    pub fn new(paths: OcrPaths, registry: OcrRegistry) -> Self {
        let (settings, config_error) = match OcrSettings::load_from(&paths.config_file) {
            Ok(settings) => (settings, None),
            Err(error) => (OcrSettings::default(), Some(error.to_string())),
        };
        Self {
            inner: Arc::new(OcrServiceInner {
                paths,
                registry,
                state: Mutex::new(OcrState {
                    settings,
                    pending_current: None,
                    active_downloads: HashMap::new(),
                    cancel_requests: HashSet::new(),
                    last_errors: HashMap::new(),
                    config_error,
                }),
                backends: Mutex::new(HashMap::new()),
                condvar: Condvar::new(),
                #[cfg(test)]
                probe_count: std::sync::atomic::AtomicUsize::new(0),
            }),
        }
    }

    pub fn with_builtin_registry(paths: OcrPaths) -> Self {
        Self::new(paths, OcrRegistry::builtin())
    }

    pub fn paths(&self) -> &OcrPaths {
        &self.inner.paths
    }

    pub fn registry(&self) -> &OcrRegistry {
        &self.inner.registry
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, OcrState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn enabled(&self) -> bool {
        self.lock_state().settings.enabled
    }

    pub fn settings(&self) -> OcrSettings {
        self.lock_state().settings.clone()
    }

    pub fn config_error(&self) -> Option<String> {
        self.lock_state().config_error.clone()
    }

    /// Toggle the master OCR switch and persist the config file. Does not probe
    /// or create model directories.
    pub fn set_enabled(&self, enabled: bool) -> Result<(), OcrError> {
        let mut state = self.lock_state();
        if state.settings.enabled == enabled {
            return Ok(());
        }
        let previous = state.settings.enabled;
        state.settings.enabled = enabled;
        match state.settings.save_to(&self.inner.paths.config_file) {
            Ok(()) => {
                state.config_error = None;
                drop(state);
                if !enabled {
                    // OCR off must not keep models loaded in memory.
                    self.lock_backends().clear();
                }
                Ok(())
            }
            Err(error) => {
                state.settings.enabled = previous;
                Err(error)
            }
        }
    }

    /// List all schemes and their statuses. Requires OCR to be enabled so the
    /// disabled state performs zero directory probing.
    pub fn list_statuses(&self) -> Result<Vec<OcrPlanListing>, OcrError> {
        if !self.enabled() {
            return Err(OcrError::Disabled);
        }
        Ok(self.build_listings())
    }

    /// List all schemes and statuses for the graphical settings page. Unlike
    /// `/ocr list`, this explicitly probes the models directory even while OCR
    /// is switched off so users can see installed/downloading state.
    pub fn list_statuses_for_settings(&self) -> Vec<OcrPlanListing> {
        self.build_listings()
    }

    fn build_listings(&self) -> Vec<OcrPlanListing> {
        let (active, errors, settings) = {
            let state = self.lock_state();
            (
                state.active_downloads.clone(),
                state.last_errors.clone(),
                state.settings.clone(),
            )
        };
        let mut listings = Vec::with_capacity(self.inner.registry.plans().len());
        for plan in self.inner.registry.plans() {
            self.note_probe();
            let status = if let Some(progress) = active.get(&plan.id) {
                OcrPlanStatus::Downloading {
                    downloaded_bytes: progress.downloaded_bytes,
                    total_bytes: progress.total_bytes,
                }
            } else {
                determine_plan_status(&self.inner.paths.models_root, plan)
            };
            listings.push(OcrPlanListing {
                plan: plan.clone(),
                status,
                last_error: errors.get(&plan.id).cloned(),
                installed: settings.installed_plans.contains(&plan.id),
                current: settings.current_plan.as_deref() == Some(plan.id.as_str()),
            });
        }
        listings
    }

    /// Status of one scheme by id or display name.
    pub fn status(&self, query: &str) -> Result<OcrPlanStatus, OcrError> {
        if !self.enabled() {
            return Err(OcrError::Disabled);
        }
        let plan = self
            .inner
            .registry
            .find(query)
            .cloned()
            .ok_or_else(|| OcrError::UnknownPlan(query.to_string()))?;
        if let Some(progress) = self.download_progress(&plan.id) {
            return Ok(OcrPlanStatus::Downloading {
                downloaded_bytes: progress.downloaded_bytes,
                total_bytes: progress.total_bytes,
            });
        }
        self.note_probe();
        Ok(determine_plan_status(&self.inner.paths.models_root, &plan))
    }

    /// Select a scheme. If it is already verified on disk, it becomes current
    /// immediately; otherwise a background download starts and the scheme
    /// becomes current once verified. Multiple schemes may stay installed and
    /// switching is immediate.
    pub fn use_plan(&self, query: &str) -> Result<OcrUseOutcome, OcrError> {
        if !self.enabled() {
            return Err(OcrError::Disabled);
        }
        let plan = self
            .inner
            .registry
            .find(query)
            .cloned()
            .ok_or_else(|| OcrError::UnknownPlan(query.to_string()))?;
        if let Some(reason) = &plan.unavailable_reason {
            return Err(OcrError::PlanUnavailable {
                plan: plan.id.clone(),
                reason: reason.clone(),
            });
        }

        let mut state = self.lock_state();
        if state.active_downloads.contains_key(&plan.id) {
            state.pending_current = Some(plan.id.clone());
            return Ok(OcrUseOutcome::AlreadyDownloading {
                plan_id: plan.id.clone(),
                plan_name: plan.name.clone(),
            });
        }
        drop(state);

        self.note_probe();
        let status = determine_plan_status(&self.inner.paths.models_root, &plan);
        if status.is_ready() {
            let mut state = self.lock_state();
            if !state.settings.installed_plans.contains(&plan.id) {
                state.settings.installed_plans.push(plan.id.clone());
            }
            state.settings.current_plan = Some(plan.id.clone());
            state.settings.save_to(&self.inner.paths.config_file)?;
            state.config_error = None;
            return Ok(OcrUseOutcome::Selected {
                plan_id: plan.id.clone(),
                plan_name: plan.name.clone(),
            });
        }

        let mut state = self.lock_state();
        if state.active_downloads.contains_key(&plan.id) {
            state.pending_current = Some(plan.id.clone());
            return Ok(OcrUseOutcome::AlreadyDownloading {
                plan_id: plan.id.clone(),
                plan_name: plan.name.clone(),
            });
        }
        let total_bytes = plan.total_size_bytes();
        state.active_downloads.insert(
            plan.id.clone(),
            OcrDownloadProgress {
                downloaded_bytes: 0,
                total_bytes,
            },
        );
        state.pending_current = Some(plan.id.clone());
        state.last_errors.remove(&plan.id);
        drop(state);

        self.spawn_download(plan.clone(), true);
        Ok(OcrUseOutcome::DownloadStarted {
            plan_id: plan.id,
            plan_name: plan.name,
        })
    }

    /// Start downloading a scheme without selecting it as current on success.
    pub fn download_plan(&self, query: &str) -> Result<OcrUseOutcome, OcrError> {
        if !self.enabled() {
            return Err(OcrError::Disabled);
        }
        let plan = self
            .inner
            .registry
            .find(query)
            .cloned()
            .ok_or_else(|| OcrError::UnknownPlan(query.to_string()))?;
        if let Some(reason) = &plan.unavailable_reason {
            return Err(OcrError::PlanUnavailable {
                plan: plan.id.clone(),
                reason: reason.clone(),
            });
        }
        let mut state = self.lock_state();
        if state.active_downloads.contains_key(&plan.id) {
            return Ok(OcrUseOutcome::AlreadyDownloading {
                plan_id: plan.id,
                plan_name: plan.name,
            });
        }
        let total_bytes = plan.total_size_bytes();
        state.active_downloads.insert(
            plan.id.clone(),
            OcrDownloadProgress {
                downloaded_bytes: 0,
                total_bytes,
            },
        );
        state.cancel_requests.remove(&plan.id);
        state.last_errors.remove(&plan.id);
        drop(state);
        self.spawn_download(plan.clone(), false);
        Ok(OcrUseOutcome::DownloadStarted {
            plan_id: plan.id,
            plan_name: plan.name,
        })
    }

    /// Request cancellation of an in-flight background download.
    pub fn cancel_download(&self, query: &str) -> Result<String, OcrError> {
        let plan = self
            .inner
            .registry
            .find(query)
            .cloned()
            .ok_or_else(|| OcrError::UnknownPlan(query.to_string()))?;
        let mut state = self.lock_state();
        if !state.active_downloads.contains_key(&plan.id) {
            return Err(OcrError::InvalidInput(format!(
                "OCR scheme '{}' is not downloading",
                plan.id
            )));
        }
        state.cancel_requests.insert(plan.id.clone());
        if state.pending_current.as_deref() == Some(plan.id.as_str()) {
            state.pending_current = None;
        }
        Ok(format!(
            "Cancellation requested for OCR scheme '{}' ({})",
            plan.name, plan.id
        ))
    }

    /// Delete downloaded model files for a scheme and clear its installed /
    /// current selection. Refuses while a download is active.
    pub fn remove_plan(&self, query: &str) -> Result<String, OcrError> {
        let plan = self
            .inner
            .registry
            .find(query)
            .cloned()
            .ok_or_else(|| OcrError::UnknownPlan(query.to_string()))?;
        let mut state = self.lock_state();
        if state.active_downloads.contains_key(&plan.id) {
            return Err(OcrError::AlreadyDownloading(plan.id.clone()));
        }
        let dir = plan_directory(&self.inner.paths.models_root, &plan);
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|error| OcrError::Io {
                path: dir.clone(),
                message: error.to_string(),
            })?;
        }
        state.settings.installed_plans.retain(|id| id != &plan.id);
        if state.settings.current_plan.as_deref() == Some(plan.id.as_str()) {
            state.settings.current_plan = None;
        }
        state.cancel_requests.remove(&plan.id);
        state.last_errors.remove(&plan.id);
        match state.settings.save_to(&self.inner.paths.config_file) {
            Ok(()) => state.config_error = None,
            Err(error) => state.config_error = Some(error.to_string()),
        }
        drop(state);
        self.lock_backends().remove(&plan.id);
        Ok(format!("Removed OCR scheme '{}' ({})", plan.name, plan.id))
    }

    pub fn download_progress(&self, plan_id: &str) -> Option<OcrDownloadProgress> {
        self.lock_state().active_downloads.get(plan_id).copied()
    }

    pub fn last_error(&self, plan_id: &str) -> Option<String> {
        self.lock_state().last_errors.get(plan_id).cloned()
    }

    /// Wait until the background download for `plan_id` finishes (used by
    /// tests and shutdown/tooling; the UI polls status instead of blocking).
    pub fn wait_for_download(&self, plan_id: &str) {
        let mut state = self.lock_state();
        while state.active_downloads.contains_key(plan_id) {
            state = self
                .inner
                .condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Execute a parsed `/ocr` command and return a status message for the UI.
    pub fn run_command(&self, command: OcrCommand) -> Result<String, OcrError> {
        match command {
            OcrCommand::On => {
                self.set_enabled(true)?;
                Ok("OCR enabled. Run /ocr list to inspect schemes and statuses.".to_string())
            }
            OcrCommand::Off => {
                self.set_enabled(false)?;
                Ok("OCR disabled.".to_string())
            }
            OcrCommand::List => self.format_listing(),
            OcrCommand::Use { plan } => match self.use_plan(&plan)? {
                OcrUseOutcome::Selected { plan_id, plan_name } => {
                    Ok(format!("OCR scheme selected: {plan_name} ({plan_id})"))
                }
                OcrUseOutcome::DownloadStarted { plan_id, plan_name } => Ok(format!(
                    "Downloading OCR scheme '{plan_name}' ({plan_id}) in background; run /ocr list to check progress."
                )),
                OcrUseOutcome::AlreadyDownloading { plan_id, plan_name } => Ok(format!(
                    "OCR scheme '{plan_name}' ({plan_id}) is already downloading; run /ocr list to check progress."
                )),
            },
            OcrCommand::Page => Err(OcrError::InvalidInput(
                "/ocr page is handled by the UI shell for the current document".to_string(),
            )),
        }
    }

    fn format_listing(&self) -> Result<String, OcrError> {
        let listings = self.list_statuses()?;
        let mut out = String::from("OCR schemes:\n");
        for item in listings {
            let marker = if item.current { "*" } else { " " };
            let languages = item.plan.languages.join(",");
            let status_label = match &item.plan.unavailable_reason {
                Some(reason) => format!("not available ({reason})"),
                None => item.status.label(),
            };
            out.push_str(&format!(
                "{marker} {} — {} [{}] {} — {}\n",
                item.plan.id,
                item.plan.name,
                languages,
                format_size(item.plan.total_size_bytes()),
                status_label
            ));
            if let Some(error) = item.last_error {
                out.push_str(&format!("    last error: {error}\n"));
            }
        }
        let current = self
            .lock_state()
            .settings
            .current_plan
            .clone()
            .unwrap_or_else(|| "none".to_string());
        out.push_str(&format!("Current scheme: {current}"));
        Ok(out)
    }

    fn spawn_download(&self, plan: OcrPlan, select_when_idle: bool) {
        let service = self.clone();
        let plan_id = plan.id.clone();
        thread::spawn(move || {
            let progress_service = service.clone();
            let progress_plan_id = plan_id.clone();
            let mut on_progress = move |progress: OcrDownloadProgress| {
                let inner = &progress_service.inner;
                let mut state = inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state
                    .active_downloads
                    .insert(progress_plan_id.clone(), progress);
                inner.condvar.notify_all();
            };
            let cancel_service = service.clone();
            let cancel_plan_id = plan_id.clone();
            let cancelled = move || {
                cancel_service
                    .lock_state()
                    .cancel_requests
                    .contains(&cancel_plan_id)
            };
            let result = download_and_install_plan_cancellable(
                &service.inner.paths.models_root,
                &plan,
                &mut on_progress,
                &cancelled,
            );
            drop(on_progress);
            drop(cancelled);

            let inner = &service.inner;
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.active_downloads.remove(&plan_id);
            state.cancel_requests.remove(&plan_id);
            match result {
                Ok(()) => {
                    state.last_errors.remove(&plan_id);
                    if !state.settings.installed_plans.contains(&plan_id) {
                        state.settings.installed_plans.push(plan_id.clone());
                    }
                    if state.pending_current.as_deref() == Some(plan_id.as_str()) {
                        state.settings.current_plan = Some(plan_id.clone());
                        state.pending_current = None;
                    } else if select_when_idle && state.settings.current_plan.is_none() {
                        state.settings.current_plan = Some(plan_id.clone());
                    }
                    match state.settings.save_to(&inner.paths.config_file) {
                        Ok(()) => state.config_error = None,
                        Err(error) => state.config_error = Some(error.to_string()),
                    }
                }
                Err(OcrError::Cancelled(_)) => {
                    if state.pending_current.as_deref() == Some(plan_id.as_str()) {
                        state.pending_current = None;
                    }
                }
                Err(error) => {
                    state.last_errors.insert(plan_id.clone(), error.to_string());
                    if state.pending_current.as_deref() == Some(plan_id.as_str()) {
                        state.pending_current = None;
                    }
                    if let Some(index) = state
                        .settings
                        .installed_plans
                        .iter()
                        .position(|id| id == &plan_id)
                    {
                        state.settings.installed_plans.remove(index);
                    }
                    if state.settings.current_plan.as_deref() == Some(plan_id.as_str()) {
                        state.settings.current_plan = None;
                    }
                    if let Err(error) = state.settings.save_to(&inner.paths.config_file) {
                        state.config_error = Some(error.to_string());
                    }
                }
            }
            inner.condvar.notify_all();
        });
    }

    fn lock_backends(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<PpOcrBackend>>> {
        self.inner
            .backends
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Run OCR for the current scheme on one region. The caller should invoke
    /// this from a background thread; the loaded backend is cached per scheme.
    pub fn recognize_current_region(
        &self,
        region: &OcrImageRegion<'_>,
    ) -> Result<OcrRecognition, OcrError> {
        let start = std::time::Instant::now();
        let (_, backend) = self.current_plan_backend()?;
        let spans = backend.recognize(region)?;
        Ok(OcrRecognition {
            spans,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    /// Run whole-page OCR on the current document image using the current
    /// scheme. The image is tiled according to the detector's max-side limit
    /// with overlap, overlapping line boxes are merged, and results are mapped
    /// to `DocSpace`. Calls `progress` after each tile/line and polls
    /// `cancelled` between steps so callers can cancel from another thread.
    pub fn recognize_current_page(
        &self,
        region: &OcrImageRegion<'_>,
        doc_size: core_types::DocSize,
        progress: &mut dyn FnMut(OcrPageProgress),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<OcrRecognition, OcrError> {
        let start = std::time::Instant::now();
        let (plan, backend) = self.current_plan_backend()?;
        let limit_side_len = plan.pipeline.detector.limit_side_len;
        let spans = recognize_page_with(
            region,
            doc_size,
            limit_side_len,
            progress,
            cancelled,
            |_tile, tile_region| {
                Ok(backend
                    .detect_region(tile_region)?
                    .into_iter()
                    .map(|bbox| OcrLineBox {
                        x0: bbox.x0,
                        y0: bbox.y0,
                        x1: bbox.x1,
                        y1: bbox.y1,
                        score: bbox.score,
                    })
                    .collect())
            },
            |full_region, line| {
                let bbox = DetectionBox {
                    x0: line.x0,
                    y0: line.y0,
                    x1: line.x1,
                    y1: line.y1,
                    score: line.score,
                };
                backend.recognize_line(full_region, &bbox)
            },
        )?;
        Ok(OcrRecognition {
            spans,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    fn current_plan_backend(&self) -> Result<(OcrPlan, Arc<PpOcrBackend>), OcrError> {
        let (enabled, current_plan) = {
            let state = self.lock_state();
            (state.settings.enabled, state.settings.current_plan.clone())
        };
        if !enabled {
            return Err(OcrError::Disabled);
        }
        let plan_id = current_plan.ok_or_else(|| {
            OcrError::ModelNotReady(
                "no OCR scheme selected; run /ocr use pp-ocrv6-tiny".to_string(),
            )
        })?;
        let plan = self
            .inner
            .registry
            .find_by_id(&plan_id)
            .cloned()
            .ok_or_else(|| {
                OcrError::ModelNotReady(format!(
                    "selected OCR scheme '{plan_id}' is not in the registry"
                ))
            })?;
        if let Some(reason) = &plan.unavailable_reason {
            return Err(OcrError::PlanUnavailable {
                plan: plan.id.clone(),
                reason: reason.clone(),
            });
        }
        self.note_probe();
        let status = determine_plan_status(&self.inner.paths.models_root, &plan);
        if !status.is_ready() {
            return Err(OcrError::ModelNotReady(format!(
                "OCR scheme '{}' is {}; run /ocr use {} to download and verify it",
                plan.id,
                status.label(),
                plan.id
            )));
        }
        let backend = self.backend_for_plan(&plan)?;
        Ok((plan, backend))
    }

    fn backend_for_plan(&self, plan: &OcrPlan) -> Result<Arc<PpOcrBackend>, OcrError> {
        if let Some(existing) = self.lock_backends().get(&plan.id).cloned() {
            return Ok(existing);
        }
        let loaded = Arc::new(PpOcrBackend::load(
            plan,
            &self.inner.paths.models_root,
            DEFAULT_OCR_CONFIDENCE_THRESHOLD,
        )?);
        let mut cache = self.lock_backends();
        Ok(cache
            .entry(plan.id.clone())
            .or_insert_with(|| loaded)
            .clone())
    }

    fn note_probe(&self) {
        #[cfg(test)]
        self.inner
            .probe_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn probe_count(&self) -> usize {
        self.inner
            .probe_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::{
        OcrModelFile, OcrPipelineSpec, OcrPlanStatus, OcrRecognizerSpec, OcrRegistry,
        storage::write_ready_marker,
    };
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peji-ocr-service-test-{}-{id}-{label}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn test_paths(root: &Path) -> OcrPaths {
        OcrPaths {
            config_file: root.join("config.toml"),
            models_root: root.join("ocr"),
        }
    }

    fn make_ready_plan(root: &Path, plan: &OcrPlan) {
        let dir = super::super::plan_directory(root, plan);
        std::fs::create_dir_all(&dir).expect("create plan dir");
        for file in &plan.files {
            std::fs::write(
                dir.join(&file.file_name),
                vec![0_u8; file.size_bytes as usize],
            )
            .expect("write model file");
        }
        write_ready_marker(&dir, plan).expect("write ready marker");
    }

    fn custom_plan(id: &str, name: &str, url: String, content: &[u8], sha256: String) -> OcrPlan {
        OcrPlan {
            id: id.to_string(),
            name: name.to_string(),
            languages: vec!["en".to_string()],
            files: vec![OcrModelFile {
                file_name: "model.bin".to_string(),
                url,
                sha256,
                size_bytes: content.len() as u64,
            }],
            pipeline: OcrPipelineSpec::ppocr_default(
                "model.bin",
                vec![OcrRecognizerSpec::ppocr_default("model.bin", "model.bin")],
            ),
            unavailable_reason: None,
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{byte:02x}");
        }
        out
    }

    #[test]
    fn disabled_service_performs_zero_directory_probes() {
        let dir = TempDir::new("zero-probe");
        let paths = test_paths(&dir.path);
        let service = OcrService::with_builtin_registry(paths.clone());
        assert!(!service.enabled());
        assert_eq!(service.probe_count(), 0);
        assert!(!paths.models_root.exists());

        assert!(matches!(service.list_statuses(), Err(OcrError::Disabled)));
        assert!(matches!(
            service.status("pp-ocrv6-tiny"),
            Err(OcrError::Disabled)
        ));
        assert!(matches!(
            service.use_plan("pp-ocrv6-tiny"),
            Err(OcrError::Disabled)
        ));
        assert!(matches!(
            service.run_command(OcrCommand::List),
            Err(OcrError::Disabled)
        ));
        let region = crate::ocr::OcrImageRegion {
            width: 1,
            height: 1,
            rgba: &[255, 255, 255, 255],
        };
        assert!(matches!(
            service.recognize_current_region(&region),
            Err(OcrError::Disabled)
        ));
        assert_eq!(service.probe_count(), 0, "disabled paths must not probe");
        assert!(!paths.models_root.exists());
        assert!(!paths.config_file.exists());
    }

    #[test]
    fn enabled_without_selected_or_ready_scheme_reports_model_not_ready() {
        let dir = TempDir::new("not-ready");
        let paths = test_paths(&dir.path);
        let service = OcrService::with_builtin_registry(paths.clone());
        service.set_enabled(true).expect("enable OCR");
        let region = crate::ocr::OcrImageRegion {
            width: 1,
            height: 1,
            rgba: &[255, 255, 255, 255],
        };
        let error = service.recognize_current_region(&region).unwrap_err();
        assert!(matches!(error, OcrError::ModelNotReady(_)));
        assert!(error.to_string().contains("no OCR scheme selected"));

        let files = ["det.onnx", "rec.onnx", "dict.yml"]
            .into_iter()
            .map(|file_name| OcrModelFile {
                file_name: file_name.to_string(),
                url: "file:///unused".to_string(),
                sha256: "0".repeat(64),
                size_bytes: 8,
            })
            .collect();
        let plan = OcrPlan {
            id: "bad-onnx".to_string(),
            name: "Bad ONNX".to_string(),
            languages: vec!["en".to_string()],
            files,
            pipeline: OcrPipelineSpec::ppocr_default(
                "det.onnx",
                vec![OcrRecognizerSpec::ppocr_default("rec.onnx", "dict.yml")],
            ),
            unavailable_reason: None,
        };
        make_ready_plan(&paths.models_root, &plan);
        let registry = OcrRegistry::from_plans(vec![plan]).unwrap();
        let service = OcrService::new(paths, registry);
        service
            .use_plan("bad-onnx")
            .expect("ready plan should be selectable");
        // Placeholder model content is not a valid ONNX model: the backend
        // must report a clear error rather than panic.
        let error = service.recognize_current_region(&region).unwrap_err();
        assert!(matches!(error, OcrError::Backend(_)));
        assert!(error.to_string().contains("no input/output nodes"));
    }

    #[test]
    fn ocr_on_then_list_shows_both_builtin_schemes_and_statuses() {
        let dir = TempDir::new("list");
        let paths = test_paths(&dir.path);
        let service = OcrService::with_builtin_registry(paths);

        assert!(!service.enabled());
        let on = service.run_command(OcrCommand::On).expect("enable OCR");
        assert!(on.contains("OCR enabled"));
        assert!(service.enabled());

        let listing = service.run_command(OcrCommand::List).expect("list schemes");
        assert!(listing.contains("pp-ocrv6-tiny"));
        assert!(listing.contains("PP-OCRv6 Tiny (Chinese + English)"));
        assert!(listing.contains("pp-ocrv5-multilingual"));
        assert!(listing.contains("PP-OCRv5 Standard Multilingual"));
        assert!(listing.contains("[zh,zh-Hant,en,ja,ko,fr,de,es,ru]"));
        assert!(listing.contains("51.0 MB"));
        assert!(listing.contains("not downloaded"));
        assert!(!listing.contains("not available"));
        assert!(listing.contains("Current scheme: none"));

        let off = service.run_command(OcrCommand::Off).expect("disable OCR");
        assert!(off.contains("OCR disabled"));
        assert!(!service.enabled());
        assert!(matches!(
            service.run_command(OcrCommand::List),
            Err(OcrError::Disabled)
        ));
    }

    #[test]
    fn multiple_ready_schemes_switch_without_restart_and_persist() {
        let dir = TempDir::new("switch");
        let paths = test_paths(&dir.path);
        let plans = vec![
            custom_plan(
                "plan-a",
                "Plan A",
                "file:///unused-a".to_string(),
                b"aaaa",
                sha256_hex(b"aaaa"),
            ),
            custom_plan(
                "plan-b",
                "Plan B",
                "file:///unused-b".to_string(),
                b"bbbb",
                sha256_hex(b"bbbb"),
            ),
        ];
        let registry = OcrRegistry::from_plans(plans.clone()).expect("registry");
        for plan in &plans {
            make_ready_plan(&paths.models_root, plan);
        }
        let service = OcrService::new(paths.clone(), registry);
        service.set_enabled(true).expect("enable OCR");

        let first = service.run_command(OcrCommand::Use {
            plan: "plan-a".to_string(),
        });
        assert!(first.unwrap().contains("Plan A"));
        let settings = service.settings();
        assert_eq!(settings.current_plan.as_deref(), Some("plan-a"));
        assert_eq!(settings.installed_plans, vec!["plan-a"]);

        let second = service.run_command(OcrCommand::Use {
            plan: "Plan B".to_string(),
        });
        assert!(second.unwrap().contains("Plan B"));
        let settings = service.settings();
        assert_eq!(settings.current_plan.as_deref(), Some("plan-b"));
        assert_eq!(settings.installed_plans, vec!["plan-a", "plan-b"]);

        let switched_back = service.run_command(OcrCommand::Use {
            plan: "plan-a".to_string(),
        });
        assert!(switched_back.unwrap().contains("Plan A"));
        assert_eq!(service.settings().current_plan.as_deref(), Some("plan-a"));

        // A fresh service loads the persisted settings from the config file.
        let reloaded = OcrService::new(paths, OcrRegistry::from_plans(plans).unwrap());
        assert!(reloaded.enabled());
        assert_eq!(reloaded.settings().current_plan.as_deref(), Some("plan-a"));
        assert_eq!(
            reloaded.settings().installed_plans,
            vec!["plan-a", "plan-b"]
        );
    }

    #[test]
    fn background_download_is_queryable_verifies_and_selects_scheme() {
        let dir = TempDir::new("background");
        let paths = test_paths(&dir.path);
        let content: Vec<u8> = (0..128 * 1024).map(|value| (value % 251) as u8).collect();
        let source = dir.path.join("source.bin");
        std::fs::write(&source, &content).expect("write source fixture");
        let plan = custom_plan(
            "local-plan",
            "Local Plan",
            format!("file://{}", source.display()),
            &content,
            sha256_hex(&content),
        );
        let registry = OcrRegistry::from_plans(vec![plan.clone()]).expect("registry");
        let service = OcrService::new(paths.clone(), registry);
        service.set_enabled(true).expect("enable OCR");

        let outcome = service
            .run_command(OcrCommand::Use {
                plan: "local-plan".to_string(),
            })
            .expect("start download");
        assert!(outcome.contains("background") || outcome.contains("selected"));
        service.wait_for_download("local-plan");
        assert_eq!(service.status("local-plan").unwrap(), OcrPlanStatus::Ready);
        let settings = service.settings();
        assert_eq!(settings.current_plan.as_deref(), Some("local-plan"));
        assert_eq!(settings.installed_plans, vec!["local-plan"]);
        assert!(service.download_progress("local-plan").is_none());
        assert_eq!(
            std::fs::read(paths.models_root.join("local-plan").join("model.bin")).unwrap(),
            content
        );
    }

    #[test]
    fn background_download_progress_can_be_observed_while_running() {
        let dir = TempDir::new("progress");
        let paths = test_paths(&dir.path);
        let content: Vec<u8> = vec![42_u8; 64 * 1024];
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind server");
        let address = listener.local_addr().unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let body = content.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            std::io::Write::write_all(&mut stream, header.as_bytes()).unwrap();
            std::io::Write::write_all(&mut stream, &body[..body.len() / 2]).unwrap();
            std::io::Write::flush(&mut stream).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
            std::io::Write::write_all(&mut stream, &body[body.len() / 2..]).unwrap();
            std::io::Write::flush(&mut stream).unwrap();
        });

        let plan = custom_plan(
            "slow-plan",
            "Slow Plan",
            format!("http://{address}/model.bin"),
            &content,
            sha256_hex(&content),
        );
        let registry = OcrRegistry::from_plans(vec![plan]).expect("registry");
        let service = OcrService::new(paths, registry);
        service.set_enabled(true).expect("enable OCR");
        service.use_plan("slow-plan").expect("start download");

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut observed = None;
        while Instant::now() < deadline {
            if let Some(progress) = service.download_progress("slow-plan")
                && progress.downloaded_bytes > 0
                && progress.downloaded_bytes < progress.total_bytes
            {
                observed = Some(progress);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let observed = observed.expect("expected in-flight progress to be queryable");
        assert!(observed.fraction() > 0.0 && observed.fraction() < 1.0);
        let listings = service.list_statuses().expect("list while enabled");
        assert!(matches!(
            listings[0].status,
            OcrPlanStatus::Downloading { .. }
        ));
        release_tx.send(()).expect("release server");
        service.wait_for_download("slow-plan");
        server.join().expect("server thread");
        assert_eq!(service.status("slow-plan").unwrap(), OcrPlanStatus::Ready);
    }

    #[test]
    fn in_flight_download_can_be_cancelled_cleanly() {
        let dir = TempDir::new("cancel");
        let paths = test_paths(&dir.path);
        let content: Vec<u8> = vec![7_u8; 256 * 1024];
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind server");
        let address = listener.local_addr().unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let body = content.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 1024];
            let _ = std::io::Read::read(&mut stream, &mut request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            std::io::Write::write_all(&mut stream, header.as_bytes()).unwrap();
            std::io::Write::write_all(&mut stream, &body[..body.len() / 4]).unwrap();
            std::io::Write::flush(&mut stream).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
            let _ = std::io::Write::write_all(&mut stream, &body[body.len() / 4..]);
        });
        let plan = custom_plan(
            "cancel-plan",
            "Cancel Plan",
            format!("http://{address}/model.bin"),
            &content,
            sha256_hex(&content),
        );
        let registry = OcrRegistry::from_plans(vec![plan]).expect("registry");
        let service = OcrService::new(paths.clone(), registry);
        service.set_enabled(true).expect("enable OCR");
        service.download_plan("cancel-plan").expect("start download");

        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if service
                .download_progress("cancel-plan")
                .is_some_and(|progress| progress.downloaded_bytes > 0)
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let message = service.cancel_download("cancel-plan").expect("cancel");
        assert!(message.contains("Cancellation"));
        release_tx.send(()).expect("release server");
        service.wait_for_download("cancel-plan");
        server.join().expect("server thread");

        assert_eq!(
            service.status("cancel-plan").unwrap(),
            OcrPlanStatus::NotDownloaded
        );
        assert!(service.last_error("cancel-plan").is_none());
        assert!(service.settings().installed_plans.is_empty());
        assert!(service.settings().current_plan.is_none());
        let plan_dir = paths.models_root.join("cancel-plan");
        if plan_dir.exists() {
            let leftovers: Vec<_> = std::fs::read_dir(&plan_dir)
                .unwrap()
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".part"))
                .collect();
            assert!(leftovers.is_empty(), "leftover partial files: {leftovers:?}");
        }
    }

    #[test]
    fn downloaded_plan_can_be_removed_and_clears_installed_state() {
        let dir = TempDir::new("remove");
        let paths = test_paths(&dir.path);
        let content = b"removable model bytes".to_vec();
        let source = dir.path.join("source.bin");
        std::fs::write(&source, &content).expect("write source fixture");
        let plan = custom_plan(
            "remove-plan",
            "Remove Plan",
            format!("file://{}", source.display()),
            &content,
            sha256_hex(&content),
        );
        let registry = OcrRegistry::from_plans(vec![plan]).expect("registry");
        let service = OcrService::new(paths.clone(), registry);
        service.set_enabled(true).expect("enable OCR");
        service.download_plan("remove-plan").expect("start download");
        service.wait_for_download("remove-plan");
        assert_eq!(service.status("remove-plan").unwrap(), OcrPlanStatus::Ready);
        assert_eq!(service.settings().installed_plans, vec!["remove-plan"]);
        assert!(service.settings().current_plan.is_none());

        let message = service.remove_plan("remove-plan").expect("remove plan");
        assert!(message.contains("Removed"));
        assert!(!paths.models_root.join("remove-plan").exists());
        assert!(service.settings().installed_plans.is_empty());
        assert!(service.settings().current_plan.is_none());
        assert_eq!(
            service.status("remove-plan").unwrap(),
            OcrPlanStatus::NotDownloaded
        );
    }

    #[test]
    fn failed_checksum_download_keeps_checksum_failed_status_and_error() {
        let dir = TempDir::new("bad-checksum");
        let paths = test_paths(&dir.path);
        let content = b"wrong bytes".to_vec();
        let source = dir.path.join("source.bin");
        std::fs::write(&source, &content).expect("write source fixture");
        let plan = custom_plan(
            "bad-plan",
            "Bad Plan",
            format!("file://{}", source.display()),
            &content,
            "0".repeat(64),
        );
        let registry = OcrRegistry::from_plans(vec![plan]).expect("registry");
        let service = OcrService::new(paths.clone(), registry);
        service.set_enabled(true).expect("enable OCR");
        service.use_plan("bad-plan").expect("start download");
        service.wait_for_download("bad-plan");

        assert_eq!(
            service.status("bad-plan").unwrap(),
            OcrPlanStatus::ChecksumFailed
        );
        let error = service.last_error("bad-plan").expect("stored error");
        assert!(error.contains("checksum mismatch"));
        let listings = service.list_statuses().unwrap();
        assert_eq!(listings[0].status, OcrPlanStatus::ChecksumFailed);
        assert!(listings[0].last_error.is_some());
        assert!(
            !paths
                .models_root
                .join("bad-plan")
                .join("model.bin")
                .exists()
        );
        assert!(service.settings().installed_plans.is_empty());
    }
}
