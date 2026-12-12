//! Saved-source validity uses the installed compiler's exact dependency and
//! integrity contract, on a read-only worker. Builds keep the existing job slot.
use super::{
    App,
    actions::Popup,
    ui::{self, Action, Hit},
};
use crate::{
    engine::{lighting::transport::rtx_bake::BACKEND_ENV, paths, render::Vertex},
    map_compiler::{BuildReport, VerifyReport},
};
use std::{
    ffi::OsStr,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

#[cfg(test)]
#[path = "tests/bake_preferences.rs"]
mod tests;

const PREFERENCES_FILE: &str = "editor-settings.json";
const MAX_PREFERENCES_BYTES: u64 = 16_384;

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct Preferences {
    use_gpu_for_lighting_bakes: bool,
    #[serde(skip)]
    inherited_backend: bool,
    #[serde(skip)]
    saved: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            use_gpu_for_lighting_bakes: true,
            inherited_backend: false,
            saved: false,
        }
    }
}

impl Preferences {
    pub fn load() -> Self {
        Self::path()
            .and_then(|path| Self::read(&path))
            .unwrap_or_else(|error| {
                crate::engine::logging::warn(format_args!("Editor bake settings: {error}"));
                Self::default()
            })
            .with_inherited(std::env::var_os(BACKEND_ENV).as_deref())
    }

    pub fn toggle(&mut self) -> Result<(), String> {
        self.toggle_at(&Self::path()?)
    }

    pub fn configure(self, command: &mut Command) {
        if !self.use_gpu_for_lighting_bakes {
            let _configured = command.env(BACKEND_ENV, "cpu");
        } else if !self.inherited_backend {
            let _configured = command.env(BACKEND_ENV, "auto");
        }
        // With GPU enabled, inherit an explicitly selected backend verbatim.
    }

    pub(super) fn selection(self) -> String {
        if !self.use_gpu_for_lighting_bakes {
            return "Full CPU / editor setting".into();
        }
        let backend = crate::map_compiler::configured_bake_backend().map_or(
            "unavailable",
            crate::engine::lighting::transport::rtx_bake::BakeBackend::label,
        );
        let source = if self.inherited_backend {
            "env"
        } else if self.saved {
            "editor setting"
        } else {
            "default"
        };
        format!("Full {backend} / {source}")
    }

    const fn with_inherited(mut self, backend: Option<&OsStr>) -> Self {
        self.inherited_backend = backend.is_some();
        self
    }

    fn path() -> Result<PathBuf, String> {
        Ok(paths::user()?.config.join(PREFERENCES_FILE))
    }

    fn read(path: &Path) -> Result<Self, String> {
        if !preferences_exist(path)? {
            return Ok(Self::default());
        }
        let mut bytes = Vec::new();
        let bytes_read = fs::File::open(path)
            .and_then(|file| file.take(MAX_PREFERENCES_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|error| format!("Could not read editor settings: {error}"))?;
        if u64::try_from(bytes_read).unwrap_or(u64::MAX) > MAX_PREFERENCES_BYTES {
            return Err("Editor settings file is too large".into());
        }
        let mut preferences: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid editor settings: {error}"))?;
        preferences.saved = true;
        Ok(preferences)
    }

    fn toggle_at(&mut self, path: &Path) -> Result<(), String> {
        let updated = Self {
            use_gpu_for_lighting_bakes: !self.use_gpu_for_lighting_bakes,
            saved: true,
            ..*self
        };
        let bytes = serde_json::to_vec_pretty(&updated).map_err(|error| error.to_string())?;
        if preferences_exist(path)? {
            super::document::persistence::atomic_replace(path, &bytes)?;
        } else {
            super::document::persistence::atomic_create(path, &bytes)?;
        }
        *self = updated;
        Ok(())
    }
}

fn preferences_exist(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err("Editor settings path must be a regular file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Could not inspect editor settings: {error}")),
    }
}

struct Update {
    id: String,
    report: Result<VerifyReport, String>,
    size: Vec<String>,
}

#[derive(Default)]
pub(super) struct Planner {
    pub last_members: std::collections::BTreeMap<String, &'static str>,
    pub rows: Vec<(String, Result<VerifyReport, String>)>,
    receiver: Option<mpsc::Receiver<Update>>,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    pub size: Vec<String>,
    pub page: usize,
}
impl Planner {
    pub fn lighting_summary(&mut self, report: &BuildReport) -> String {
        if report.project_full_lighting.is_empty() {
            return report
                .full_bake_backend()
                .map_or_else(String::new, |backend| {
                    format!("Full lighting ({}). ", backend.label())
                });
        }
        self.last_members.clear();
        let mut counts = std::collections::BTreeMap::new();
        for member in &report.project_full_lighting {
            let label = member.backend.label();
            let _previous = self.last_members.insert(member.level.clone(), label);
            let count = counts.entry(label).or_insert(0_usize);
            *count = count.saturating_add(1);
        }
        let outcomes = counts
            .into_iter()
            .map(|(label, count)| format!("{count} {label}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Full lighting ({outcomes}). ")
    }

    pub fn invalidate(&mut self) {
        self.rows.clear();
        self.size.clear();
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub const fn busy(&self) -> bool {
        self.receiver.is_some()
    }
    pub fn poll(&mut self) {
        let mut done = false;
        if let Some(receiver) = &self.receiver {
            loop {
                match receiver.try_recv() {
                    Ok(row) => {
                        if !self.cancel.load(Ordering::Relaxed) {
                            self.rows.push((row.id, row.report));
                            if !row.size.is_empty() {
                                self.size = row.size;
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
            }
        }
        if done {
            self.receiver = None;
            if let Some(worker) = self.worker.take() {
                let _joined = worker.join();
            }
        }
    }
}
impl Drop for Planner {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _joined = worker.join();
        }
    }
}
impl App {
    pub(super) fn check_bakes(&mut self) -> Result<(), String> {
        self.popup = Some(Popup::Bakes);
        if self.bakes.busy() {
            return Ok(());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if doc.is_dirty() {
            return Err(
                "Bake status is unknown for unsaved edits. Save, then Check saved levels.".into(),
            );
        }
        let source = doc.root().to_path_buf();
        let exported = source.join(format!("{}.placesmap", doc.manifest().id));
        let targets: Vec<_> = doc
            .level_ids()
            .map(|id| {
                let mut packages = vec![exported.clone()];
                if let Ok(single) = crate::map_compiler::project::output_path(doc.root(), Some(id))
                {
                    packages.push(single);
                }
                (id.to_string(), packages)
            })
            .collect();
        self.bakes.size = vec!["Checking export size...".into()];
        let compiler = self.tools.compiler.clone();
        let assets = crate::engine::paths::assets()?.to_path_buf();
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancellation = Arc::clone(&cancel);
        let worker = thread::Builder::new()
            .name("places-editor-validity".into())
            .spawn(move || {
                let mut size = package_size(&exported);
                for (id, packages) in targets {
                    let mut result: Result<VerifyReport, String> =
                        Err("No output exists. Build this level to establish a valid bake.".into());
                    for package in packages.into_iter().filter(|p| p.is_file()) {
                        if cancellation.load(Ordering::Relaxed) {
                            break;
                        }
                        let checked =
                            verify(&compiler, &source, &id, &package, &assets, &cancellation);
                        let rank = |value: &Result<VerifyReport, String>| {
                            value
                                .as_ref()
                                .map_or(4_u8, |report| match report.status.as_str() {
                                    "current" => 0,
                                    "refresh" => 1,
                                    "bake" => 2,
                                    _ => 3,
                                })
                        };
                        if rank(&checked) < rank(&result) {
                            result = checked;
                        }
                        if result.as_ref().is_ok_and(|report| report.current) {
                            break;
                        }
                    }
                    if cancellation.load(Ordering::Relaxed)
                        || sender
                            .send(Update {
                                id,
                                report: result,
                                size: std::mem::take(&mut size),
                            })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        self.bakes.rows.clear();
        self.bakes.page = 0;
        self.bakes.cancel = cancel;
        self.bakes.receiver = Some(receiver);
        self.bakes.worker = Some(worker);
        Ok(())
    }
    pub(super) fn build_bake_row(&mut self, index: usize) -> Result<(), String> {
        let id = self
            .bakes
            .rows
            .get(index)
            .ok_or("Check saved levels first")?
            .0
            .clone();
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .select_level(&id)?;
        self.reset_map_selection();
        self.changed();
        self.popup = None;
        self.start_build(false)
    }
}
fn verify(
    compiler: &std::path::Path,
    source: &std::path::Path,
    id: &str,
    package: &std::path::Path,
    assets: &std::path::Path,
    cancel: &AtomicBool,
) -> Result<VerifyReport, String> {
    let mut command = std::process::Command::new(compiler);
    let _configured = command
        .arg("verify")
        .arg(source)
        .arg("--level")
        .arg(id)
        .arg("--package")
        .arg(package)
        .arg("--asset-root")
        .arg(assets)
        .arg("--json");
    let output = super::process::verify_output(&mut command, cancel)?;
    serde_json::from_slice(&output).map_err(|error| error.to_string())
}

fn package_size(path: &PathBuf) -> Vec<String> {
    let result = (|| {
        let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
        let archive_bytes = file.metadata().map_err(|error| error.to_string())?.len();
        let archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
        let entries = archive.decompressed_size().unwrap_or(0);
        // Project ZIPs deduplicate content into opaque .record blobs. Classify
        // each physical record once using its virtual member name, rather than
        // pretending every blob is an unidentifiable metadata record.
        let mut names = std::collections::BTreeMap::new();
        if let Some(project) = crate::engine::package::project::inspect(path)? {
            for level in project.levels {
                for (logical, record) in level.records {
                    let _name = names.entry(record).or_insert(logical);
                }
            }
        }
        let mut categories = std::collections::BTreeMap::<String, u64>::new();
        for index in 0..archive.len() {
            let entry = archive
                .by_index_data(index)
                .map_err(|error| error.to_string())?;
            let physical = entry.name().map_err(|error| error.to_string())?;
            let name = names
                .get(physical.as_ref())
                .map_or_else(|| physical.as_ref(), String::as_str);
            let category = if name.contains("lightmaps") {
                "lightmaps"
            } else if name.contains(".props") {
                "models"
            } else if std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mesh"))
            {
                "mesh"
            } else if std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("irradiance"))
            {
                "probes"
            } else {
                "other records"
            };
            let bytes = categories.entry(category.into()).or_default();
            *bytes = bytes.saturating_add(entry.size());
        }
        let mut sorted: Vec<_> = categories.into_iter().collect();
        sorted.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
        let mut lines = vec![
            format!("Export archive: {archive_bytes} bytes on disk (ZIP compressed)"),
            format!("Archive entries: {entries} bytes after ZIP decoding"),
        ];
        for chunk in sorted.chunks(3) {
            lines.push(
                chunk
                    .iter()
                    .map(|(name, bytes)| format!("{name}: {bytes} B"))
                    .collect::<Vec<_>>()
                    .join(" / "),
            );
        }
        Ok::<_, String>(lines)
    })();
    result.unwrap_or_else(|_| {
        vec!["Complete-project export size: unavailable until exported.".into()]
    })
}
pub(super) fn draw(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    hits.clear();
    ui::rect(
        vertices,
        [15.0, 28.0, 450.0, 211.0],
        [0.075, 0.11, 0.14, 1.0],
    );
    ui::text(
        vertices,
        "LIGHTING / SAVED LEVEL VALIDITY",
        25.0,
        36.0,
        ui::INK,
        100,
    );
    ui::text(
        vertices,
        &app.bake_preferences.selection(),
        257.0,
        36.0,
        ui::INK,
        49,
    );
    ui::text(
        vertices,
        if app.bakes.busy() {
            "Checking hashes/integrity. Cancel terminates the active check (8s shutdown grace)."
        } else if app.bakes.rows.is_empty() {
            "Unknown until checked. Save edits, then check saved levels."
        } else {
            "Select a row to build/refresh only that level; other outputs are kept."
        },
        25.0,
        48.0,
        ui::INK,
        106,
    );
    draw_rows(app, vertices, hits);
    for (x, label, action) in [
        (25.0, "< Prev", Action::Page(false)),
        (105.0, "Next >", Action::Page(true)),
    ] {
        ui::popup_button(vertices, hits, [x, 161.0, 70.0, 10.0], label, action);
    }
    ui::text(
        vertices,
        &format!(
            "Page {} / {}",
            app.bakes.page.saturating_add(1),
            app.bakes
                .rows
                .len()
                .saturating_sub(1)
                .checked_div(4)
                .unwrap_or(0)
                .saturating_add(1)
        ),
        210.0,
        163.0,
        ui::MUTED,
        40,
    );
    ui::text(
        vertices,
        "Entry bytes precede codecs; decoded data, installed cache and RAM differ.",
        25.0,
        178.0,
        ui::MUTED,
        106,
    );
    for (index, line) in app.bakes.size.iter().enumerate() {
        ui::text(
            vertices,
            line,
            25.0,
            f32::from(u16::try_from(index).unwrap_or(0)).mul_add(8.0, 188.0),
            ui::INK,
            106,
        );
    }
    let gpu = if app.bake_preferences.use_gpu_for_lighting_bakes {
        "[x] Use GPU for lighting bakes"
    } else {
        "[ ] Use GPU for lighting bakes"
    };
    for (x, width, label, action) in [
        (25.0, 72.0, "Check saved", Action::BakeStatus),
        (175.0, 72.0, "Cancel check", Action::BakeCancel),
        (253.0, 126.0, gpu, Action::ToggleGpuLightingBakes),
        (385.0, 72.0, "Close", Action::ClosePopup),
    ] {
        ui::popup_button(vertices, hits, [x, 225.0, width, 11.0], label, action);
    }
}

fn draw_rows(app: &App, vertices: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    if app.bake_preferences.inherited_backend && app.bake_preferences.use_gpu_for_lighting_bakes {
        ui::text(
            vertices,
            "env = PLACES_BAKE_BACKEND",
            323.0,
            163.0,
            ui::MUTED,
            32,
        );
    }
    for (index, (id, result)) in app
        .bakes
        .rows
        .iter()
        .enumerate()
        .skip(app.bakes.page.saturating_mul(4))
        .take(4)
    {
        let y = f32::from(u16::try_from(index % 4).unwrap_or(0)).mul_add(23.0, 63.0);
        let (label, reason) = match result {
            Ok(report) => (
                format!(
                    "{id}: {} / {}",
                    match report.status.as_str() {
                        "current" => "valid",
                        "bake" => "stale",
                        "refresh" => "metadata refresh",
                        _ => "invalid",
                    },
                    if report.bake_required {
                        "rebake required"
                    } else {
                        "reuse prepared lighting"
                    }
                ),
                report.differences.first().map_or(
                    "Dependency hashes and output integrity match.",
                    String::as_str,
                ),
            ),
            Err(error) => (format!("{id}: unknown"), error.as_str()),
        };
        let row_label = if let Some(last) = app.bakes.last_members.get(id) {
            format!("Last export ({last}) / {label}")
        } else {
            label
        };
        ui::button(
            vertices,
            hits,
            [25.0, y, 428.0, 10.0],
            &row_label,
            Action::BakeLevel(index),
            !result.as_ref().is_ok_and(|report| report.current),
        );
        ui::text(vertices, reason, 27.0, y + 12.0, ui::MUTED, 105);
    }
}
