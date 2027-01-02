//! An opened distributable has a private editable working project. Only an
//! explicit update can replace the original archive.
mod cleanup;

use std::fs;
use std::path::{Path, PathBuf};

use crate::editor::{
    App, actions::Pending, build::feedback::Kind as OperationKind, process::CompileJob,
    projects::Operation,
};
use crate::engine::package::archive;
use crate::map_compiler::{BuildReport, job};

/// The last successful publication remains playable even when newer edits
/// are in memory. A single-level output cannot stand in for a linked project.
pub(in crate::editor) struct Published {
    pub(in crate::editor) publication: Option<crate::editor::process::PlayPublication>,
    pub(in crate::editor) path: PathBuf,
    pub(in crate::editor) member: Option<String>,
    pub(in crate::editor) revision: Option<crate::editor::document::EditRevision>,
}

impl Published {
    pub(in crate::editor) fn file_label(&self) -> std::borrow::Cow<'_, str> {
        self.path.file_name().unwrap_or_default().to_string_lossy()
    }
}

pub(in crate::editor) struct PackageSession {
    work: PathBuf,
    files: cleanup::Files,
    origin: PathBuf,
    fingerprint: String,
}

impl PackageSession {
    fn new(source: &Path, cache: &Path) -> Result<Self, String> {
        let metadata = source
            .symlink_metadata()
            .map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("Open a regular .placesmap file, not a symlink".into());
        }
        let origin = fs::canonicalize(source).map_err(|error| error.to_string())?;
        let parent = fs::canonicalize(cache).map_err(|error| error.to_string())?;
        let work = archive::create_temporary_directory(&parent.join("editor-package"))?;
        let files = cleanup::Files::new(&work)?;
        Ok(Self {
            work,
            files,
            origin,
            fingerprint: String::new(),
        })
    }

    fn project(&self) -> PathBuf {
        self.work.join("source")
    }

    pub(in crate::editor) fn origin(&self) -> &Path {
        &self.origin
    }

    fn record_fingerprint(&mut self, fingerprint: &str) -> Result<(), String> {
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Compiler did not report the package identity. Reopen the project package with the current Places Editor.".into());
        }
        fingerprint.clone_into(&mut self.fingerprint);
        Ok(())
    }
}

impl Drop for PackageSession {
    fn drop(&mut self) {
        if let Err(error) = self.files.remove(&self.work) {
            crate::engine::logging::warn(format!(
                "Retained temporary editor work at {}. Check the contents before removing it. {error}",
                self.work.display()
            ));
        }
    }
}

impl App {
    pub(in crate::editor) fn play_export(&mut self) -> Result<(), String> {
        if let Some(player) = &mut self.player {
            player.stop();
            self.status = "Stopping the exported game...".into();
            return Ok(());
        }
        if self.compile.is_some() {
            return Err("Wait for the build to finish before playing its output.".into());
        }
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let package = self
            .last_package
            .as_ref()
            .ok_or("Build or export this project first.")?;
        if let Some(member) = &package.member {
            if member != doc.level_id() {
                return Err(format!(
                    "The last build contains {member}. Build this level or export the complete project."
                ));
            }
            if !doc.level().transitions.is_empty() {
                self.open_project_field(crate::editor::projects::Field::Export);
                self.focus_project_input();
                self.status =
                    "Linked levels need a complete export. Choose a destination and export.".into();
                return Ok(());
            }
        }
        let publication = package.publication.as_ref().ok_or(
            "Could not verify the published file. Build, export or reopen it before playing.",
        )?;
        let player =
            crate::editor::process::PlayJob::start(&self.tools, publication, doc.level_id())?;
        self.status = format!(
            "Opening {} in an isolated player. Newer edits stay here.",
            package.file_label()
        );
        self.player = Some(player);
        self.popup = None;
        Ok(())
    }

    pub(in crate::editor) fn reveal_export(&mut self) -> Result<(), String> {
        let folder = self
            .last_package
            .as_ref()
            .and_then(|output| output.path.parent())
            .ok_or("Build or export this project first.")?
            .to_owned();
        self.reveal_folder(&folder, "export")
    }

    /// Resolving an existing item or the parent of a new one must never
    /// select this session's temporary sources as a lasting destination.
    pub(in crate::editor) fn outside_package_work(&self, path: &Path) -> Result<PathBuf, String> {
        let Some(package) = &self.package_session else {
            return Ok(path.to_path_buf());
        };
        let resolved = fs::canonicalize(path)
            .map_err(|error| format!("Cannot resolve the selected path: {error}"))?;
        let work = fs::canonicalize(&package.work)
            .map_err(|error| format!("Cannot verify the temporary package folder: {error}"))?;
        if resolved.starts_with(work) {
            return Err("Choose a location outside the temporary package workspace. It is removed when the package closes.".into());
        }
        Ok(resolved)
    }

    pub(in crate::editor) fn check_new_destination(&self, path: &Path) -> Result<(), String> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        self.outside_package_work(parent).map(drop)
    }

    pub(in crate::editor) fn open_package(&mut self, source: &Path) -> Result<(), String> {
        if self.compile.is_some() {
            return Err("Finish or cancel the current operation before opening a package.".into());
        }
        let _selected = self.outside_package_work(source)?;
        let package = PackageSession::new(source, &crate::engine::paths::user()?.cache)?;
        self.compile = Some(
            CompileJob::operation(job::Operation::Open, &package.origin, &package.project())?
                .captured(self.document.as_ref()),
        );
        self.project_operation = Some(Operation::OpenPackage(package));
        self.status = "Opening embedded project sources; original package unchanged.".into();
        self.popup = None;
        Ok(())
    }

    pub(in crate::editor) fn update_package(
        &mut self,
        then: Option<Pending>,
    ) -> Result<(), String> {
        self.save_for(OperationKind::UpdatePackage)?;
        let package = self
            .package_session
            .as_ref()
            .ok_or("Open a source-bearing package first")?;
        let document = self.document.as_ref().ok_or("Open a project first")?;
        let job = CompileJob::operation(
            job::Operation::Export {
                expected_index: Some(package.fingerprint.clone()),
            },
            document.root(),
            &package.origin,
        );
        self.status = format!("Building update for {}", package.origin.display());
        self.compile = Some(self.track_compiler_start(OperationKind::UpdatePackage, job)?);
        self.project_operation = Some(Operation::UpdatePackage(then));
        self.popup = None;
        Ok(())
    }

    pub(in crate::editor) fn finish_project_operation(
        &mut self,
        operation: Operation,
        output: &Path,
        report: &BuildReport,
        job: &CompileJob,
    ) -> Result<(), String> {
        // A superseded Open still owns the recovered copy it must retire.
        if let Operation::OpenPackage(package) = &operation {
            package.files.recovered(output, &report.recovered)?;
        }
        let changed = self
            .document
            .as_ref()
            .map(crate::editor::Document::revision)
            != job.revision();
        if changed {
            match &operation {
                Operation::Import => {
                    self.status = format!(
                        "Recovered to {}. Your newer edits are still open.",
                        output.display()
                    );
                    return Ok(());
                }
                Operation::OpenPackage(_) => {
                    self.status =
                        "Kept newer edits. Save or discard them before opening the package again."
                            .into();
                    return Ok(());
                }
                Operation::Check => {
                    self.status =
                        "Checked the saved project. Newer edits have not been checked.".into();
                    return Ok(());
                }
                Operation::Export | Operation::UpdatePackage(_) => {}
            }
        }
        match operation {
            Operation::Import if self.has_unsaved_changes() => {
                self.status = format!(
                    "Recovered to {}. Your current work is still open.",
                    output.display()
                );
            }
            Operation::Import => self.load(output)?,
            Operation::Check => {
                self.status = "Project validated. All saved levels and links passed.".into();
            }
            Operation::Export => {
                self.export_retry = None;
                self.status = format!("Exported complete project: {}", output.display());
            }
            Operation::OpenPackage(mut package) => {
                package.record_fingerprint(&report.fingerprint)?;
                self.load(output)?;
                if let Some(document) = &mut self.document {
                    document.saved_output = Some(Box::new(package.files.clone()));
                }
                self.status = format!(
                    "Opened {}. Save or Update package rebuilds it in place.",
                    package.origin.display()
                );
                self.complete_export = Some(package.origin.clone());
                self.last_package = Some(Published {
                    publication: job.publication.clone(),
                    path: package.origin.clone(),
                    member: None,
                    revision: self
                        .document
                        .as_ref()
                        .map(crate::editor::Document::revision),
                });
                self.package_session = Some(package);
            }
            Operation::UpdatePackage(then) => {
                let package = self
                    .package_session
                    .as_mut()
                    .ok_or("Package workspace is closed")?;
                package.record_fingerprint(&report.fingerprint)?;
                if let Some(document) = &mut self.document {
                    document.published_edits = changed || document.is_dirty();
                }
                self.status = format!("Updated package: {}", output.display());
                if let Some(next) = then
                    && !self.close_after_job
                {
                    self.request(next);
                }
            }
        }
        Ok(())
    }
}
