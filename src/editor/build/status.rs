//! Saved-source validity uses the shared compiler's exact dependency and
//! integrity contract, on a read-only worker. Builds keep the existing job slot.
use crate::editor::{
    App,
    actions::Popup,
    ui::{self, Action, Hit, Paint},
};
use crate::map_compiler::{VerifyReport, job, package_path_for, project};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

struct Update {
    id: String,
    report: Result<VerifyReport, String>,
    size: Vec<String>,
}

#[derive(Default)]
pub(in crate::editor) struct Planner {
    pub rows: Vec<(String, Result<VerifyReport, String>)>,
    receiver: Option<mpsc::Receiver<Update>>,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    pub size: Vec<String>,
    pub page: usize,
}
impl Planner {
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
    pub(in crate::editor) fn check_saved_levels(&mut self) -> Result<(), String> {
        self.popup = Some(Popup::BuildStatus);
        if self.build_status.busy() {
            return Ok(());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if doc.is_dirty() {
            return Err("Save your edits before checking the project.".into());
        }
        let source = doc.root().to_path_buf();
        let exported = self
            .complete_export
            .clone()
            .unwrap_or_else(|| source.join(format!("{}.placesmap", doc.manifest().id)));
        let saved = doc.project().clone();
        self.build_status.size = vec!["Checking export size...".into()];
        let assets = crate::engine::paths::assets()?.to_path_buf();
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let context = job::Context::with_cancellation(Arc::clone(&cancel));
        let worker = thread::Builder::new()
            .name("places-editor-validity".into())
            .spawn(move || {
                let admission = check_manifest(&saved);
                let status = admission
                    .clone()
                    .and_then(|()| export_status(&source, &exported, &assets, &context));
                let (mut size, mut members) = match status {
                    Ok((size, members)) => (size, Ok(members)),
                    Err(error) => (vec![error.clone()], Err(error)),
                };
                for member in &saved.manifest().levels {
                    if context.cancelled() {
                        break;
                    }
                    let result = admission
                        .clone()
                        .and_then(|()| saved.resolve(&member.source))
                        .and_then(|level| {
                            let path = package_path_for(&level);
                            if present(&path)? {
                                return job::verify(
                                    &source,
                                    Some(&member.id),
                                    &path,
                                    &assets,
                                    &context,
                                )
                                .map_err(|error| error.to_string());
                            }
                            match &mut members {
                                Ok(verified) => verified.remove(&member.id).ok_or_else(|| {
                                    "No output exists. Build this level or export the project."
                                        .into()
                                }),
                                Err(error) => Err(error.clone()),
                            }
                        });
                    if context.cancelled()
                        || sender
                            .send(Update {
                                id: member.id.clone(),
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
        self.build_status.rows.clear();
        self.build_status.page = 0;
        self.build_status.cancel = cancel;
        self.build_status.receiver = Some(receiver);
        self.build_status.worker = Some(worker);
        Ok(())
    }
    pub(in crate::editor) fn build_saved_level(&mut self, index: usize) -> Result<(), String> {
        if self.package_session.is_some() {
            return Err("Use Update to rebuild all levels in the opened package.".into());
        }
        let id = self
            .build_status
            .rows
            .get(index)
            .ok_or("Check saved levels first")?
            .0
            .clone();
        self.switch_member(&id)?;
        self.popup = None;
        self.start_build()
    }
}

type Members = std::collections::BTreeMap<String, VerifyReport>;

fn check_manifest(saved: &crate::engine::project::ProjectFolder) -> Result<(), String> {
    let current = crate::engine::project::ProjectFolder::open(saved.root())?;
    current.ensure_saved()?;
    if saved.manifest() != current.manifest() {
        return Err("Project metadata changed on disk. Reopen before checking builds.".into());
    }
    Ok(())
}

fn present(path: &std::path::Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Archive freshness also covers thumbnails and editable metadata. Check the
/// archive once and keep each standalone build independent of that result.
fn export_status(
    source: &std::path::Path,
    path: &std::path::Path,
    assets: &std::path::Path,
    context: &job::Context,
) -> Result<(Vec<String>, Members), String> {
    if !present(path)? {
        return Ok((
            vec!["Complete project has not been exported here.".into()],
            Members::new(),
        ));
    }
    project::with_verified_package(path, |file| {
        let details = package_size(file, context);
        let report = job::verify_project(source, path, assets, context)
            .map_err(|error| format!("Cannot verify complete export · {error}"))?;
        let label = if report.current {
            format!(
                "Complete export is current · {}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
        } else if let Some(reason) = report.source_differences.first() {
            format!("Re-export required · {reason}")
        } else if !report.integrity_valid {
            "Complete export failed integrity checks. Export again.".into()
        } else {
            "Complete export contains stale levels. Export again.".into()
        };
        let members = report
            .members
            .into_iter()
            .map(|member| (member.id.clone(), member))
            .collect();
        let mut size = vec![label];
        size.extend(details);
        Ok((size, members))
    })
}

fn package_size(file: std::fs::File, context: &job::Context) -> Vec<String> {
    let result = (|| {
        let archive_bytes = file.metadata().map_err(|error| error.to_string())?.len();
        let (archive, index) = crate::engine::package::PackageReader::new_indexed(file)
            .map_err(|error| error.to_string())?;
        let mut entries = 0_u64;
        // Project ZIPs deduplicate content into opaque .record blobs. Classify
        // each physical record once using its virtual member name, rather than
        // pretending every blob is an unidentifiable metadata record.
        let mut names = std::collections::BTreeMap::new();
        if let Some(project) = index {
            for level in project.levels {
                for (logical, record) in level.records {
                    let _name = names.entry(record).or_insert(logical);
                }
            }
        }
        let mut categories = std::collections::BTreeMap::<String, u64>::new();
        for physical in archive.names() {
            if context.cancelled() {
                return Err("Cancelled".to_owned());
            }
            let size = archive.entry_size(physical)?;
            entries = entries.saturating_add(size);
            let name = names.get(physical).unwrap_or(physical);
            let category = if name.contains(".props") {
                "models"
            } else if std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mesh"))
            {
                "mesh"
            } else if name.ends_with(".navigation") || name.ends_with(".collision") {
                "simulation"
            } else {
                "other records"
            };
            let bytes = categories.entry(category.into()).or_default();
            *bytes = bytes.saturating_add(size);
        }
        let mut sorted: Vec<_> = categories.into_iter().collect();
        sorted.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
        let mut lines = vec![format!(
            "ZIP on disk {archive_bytes} B / entries after decoding {entries} B"
        )];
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
pub(in crate::editor) fn draw(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    hits.clear();
    ui::rect(
        vertices,
        [15.0, 28.0, 450.0, 211.0],
        [0.075, 0.11, 0.14, 1.0],
    );
    ui::text(
        vertices,
        "SAVED LEVELS / BUILD STATUS",
        25.0,
        36.0,
        ui::INK,
        100,
    );
    ui::text(
        vertices,
        if app.build_status.busy() {
            "Checking saved sources, dependencies and package records. Cancel stops the check safely."
        } else if app.build_status.rows.is_empty() {
            "Unknown until checked. Save edits, then check saved levels."
        } else if app.package_session.is_some() {
            "Opened package. Use Update to publish all levels together."
        } else {
            "Last saved check. Select a row to build that level. Check again after outside edits."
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
            app.build_status.page.saturating_add(1),
            app.build_status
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
        "Rows show a single build when present, otherwise the member in the complete export.",
        25.0,
        178.0,
        ui::MUTED,
        106,
    );
    for (index, line) in app.build_status.size.iter().enumerate() {
        ui::text(
            vertices,
            line,
            25.0,
            f32::from(u16::try_from(index).unwrap_or(0)).mul_add(8.0, 188.0),
            ui::INK,
            106,
        );
    }
    for (x, width, label, action) in [
        (25.0, 72.0, "Check saved", Action::CheckSavedLevels),
        (175.0, 72.0, "Cancel check", Action::CancelLevelCheck),
        (385.0, 72.0, "Close", Action::ClosePopup),
    ] {
        ui::popup_button(vertices, hits, [x, 225.0, width, 11.0], label, action);
    }
}

fn draw_rows(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    for (index, (id, result)) in app
        .build_status
        .rows
        .iter()
        .enumerate()
        .skip(app.build_status.page.saturating_mul(4))
        .take(4)
    {
        let y = f32::from(u16::try_from(index % 4).unwrap_or(0)).mul_add(23.0, 63.0);
        let (label, reason) = match result {
            Ok(report) => (
                format!(
                    "{id}   /   {}",
                    match report.status.as_str() {
                        "current" => "up to date",
                        "rebuild" => "rebuild required",
                        _ => "invalid",
                    }
                ),
                report.differences.first().map_or(
                    "Dependency hashes and output integrity match.",
                    String::as_str,
                ),
            ),
            Err(error) => (format!("{id}: unknown"), error.as_str()),
        };
        ui::button(
            vertices,
            hits,
            [25.0, y, 428.0, 10.0],
            &label,
            Action::BuildLevel(index),
            app.package_session.is_none() && !result.as_ref().is_ok_and(|report| report.current),
        );
        ui::text(vertices, reason, 27.0, y + 12.0, ui::MUTED, 105);
    }
}
