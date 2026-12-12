//! An opened distributable has a private editable working project. Only an
//! explicit update can replace the original archive.
use std::fs;
use std::path::{Path, PathBuf};

use super::{
    App, actions::Pending, operation_feedback::Kind as OperationKind, process::CompileJob,
    projects::Operation,
};
use crate::engine::package::archive;
use crate::map_compiler::BuildReport;

pub(super) struct PackageSession {
    work: PathBuf,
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
        let work = archive::create_temporary_directory(&cache.join("editor-package"))?;
        Ok(Self {
            work,
            origin,
            fingerprint: String::new(),
        })
    }

    fn project(&self) -> PathBuf {
        self.work.join("source")
    }

    pub(super) fn origin(&self) -> &Path {
        &self.origin
    }

    fn record_fingerprint(&mut self, fingerprint: &str) -> Result<(), String> {
        if fingerprint.len() != 64 || !fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Compiler did not report the package identity. Use the matching Places map compiler, then reopen the package.".into());
        }
        fingerprint.clone_into(&mut self.fingerprint);
        Ok(())
    }
}

impl Drop for PackageSession {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.work) {
            crate::engine::logging::warn(format!(
                "Could not remove temporary editor work {}: {error}",
                self.work.display()
            ));
        }
    }
}

impl App {
    pub(super) fn new_project_parent(&self, path: &Path) -> Result<PathBuf, String> {
        let Some(package) = &self.package_session else {
            return Ok(path.to_path_buf());
        };
        let parent = fs::canonicalize(path)
            .map_err(|error| format!("Cannot resolve the selected folder: {error}"))?;
        let work = fs::canonicalize(&package.work)
            .map_err(|error| format!("Cannot verify the temporary package folder: {error}"))?;
        if parent.starts_with(work) {
            return Err("Choose a folder outside the temporary package workspace. It is removed when the package closes.".into());
        }
        Ok(parent)
    }

    pub(super) fn open_package(&mut self, source: &Path) -> Result<(), String> {
        let package = PackageSession::new(source, &crate::engine::paths::user()?.cache)?;
        self.compile = Some(CompileJob::operation(
            &self.tools,
            "open-project-package",
            &package.origin,
            &package.project(),
        )?);
        self.project_operation = Some(Operation::OpenPackage(package));
        self.status = "Opening embedded project sources; original package unchanged.".into();
        self.popup = None;
        Ok(())
    }

    pub(super) fn update_package(&mut self, then: Option<Pending>) -> Result<(), String> {
        self.save_for(OperationKind::UpdatePackage)?;
        let package = self
            .package_session
            .as_ref()
            .ok_or("Open a source-bearing package first")?;
        let document = self.document.as_ref().ok_or("Open a project first")?;
        let job = CompileJob::export_project(
            &self.tools,
            document.root(),
            &package.origin,
            Some(&package.fingerprint),
            self.bake_preferences,
        );
        self.status = format!("Building update for {}", package.origin.display());
        self.compile = Some(self.track_compiler_start(OperationKind::UpdatePackage, job)?);
        self.project_operation = Some(Operation::UpdatePackage(then));
        self.popup = None;
        Ok(())
    }

    pub(super) fn finish_project_operation(
        &mut self,
        operation: Operation,
        output: &Path,
        report: &BuildReport,
    ) -> Result<(), String> {
        match operation {
            Operation::Import => self.load(output)?,
            Operation::Check => self.status = "Project validated. Version 1 is supported; no conversion needed; no files changed.".into(),
            Operation::Export => {
                self.export_retry = None;
                self.status = format!("Exported complete project: {}", output.display());
            }
            Operation::OpenPackage(mut package) => {
                package.record_fingerprint(&report.fingerprint)?;
                self.load(output)?;
                self.status = format!("Opened {}. Save or Update package rebakes it in place.", package.origin.display());
                self.package_session = Some(package);
            }
            Operation::UpdatePackage(then) => {
                let package = self.package_session.as_mut().ok_or("Package workspace is closed")?;
                package.record_fingerprint(&report.fingerprint)?;
                if let Some(document) = &mut self.document {
                    document.published_edits = false;
                }
                self.status = format!("Updated package: {}", output.display());
                if let Some(next) = then {
                    self.request(next);
                }
            }
        }
        Ok(())
    }
}
