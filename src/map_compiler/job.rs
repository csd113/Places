//! The editor and terminal share the same entry points. Each worker binds its
//! own progress and cancellation for the duration of a single operation.

use std::path::Path;

use super::{BuildReport, BuildRequest, ProjectVerifyReport, VerifyReport, distribution};

pub type Context = super::progress::Context;
pub type Error<E = String> = super::progress::Failure<E>;

#[derive(Clone, Debug)]
pub enum Operation {
    Build,
    Export { expected_index: Option<String> },
    Recover,
    Open,
    Check,
}

/// Asset selection is a startup decision. A job cannot redirect another
/// operation, a preview or the active editor to a different installation.
pub(super) fn check_assets(root: &Path) -> Result<(), String> {
    if root != crate::engine::paths::assets()? {
        return Err("The compiler request does not match the selected asset root".into());
    }
    Ok(())
}

/// Run one editor or CLI operation in the supplied job context.
///
/// # Errors
/// Returns validation, cancellation, preparation or publication failures.
pub fn execute(
    request: &BuildRequest,
    operation: Operation,
    context: &Context,
) -> Result<BuildReport, Error> {
    let label = match operation {
        Operation::Build => request.project_level.as_deref(),
        Operation::Export { expected_index: _ } => Some("project export"),
        Operation::Recover | Operation::Open => Some("source recovery"),
        Operation::Check => Some("project check"),
    };
    context.run(&request.source, label, request.workers, || {
        if !(1..=super::MAX_WORKERS).contains(&request.workers) {
            return Err(format!("Worker count must be 1..={}", super::MAX_WORKERS));
        }
        match operation {
            Operation::Build => super::build(request),
            Operation::Export { expected_index } => {
                distribution::export_with_expectation(request, expected_index.as_deref(), context)
            }
            Operation::Recover => distribution::recover(request),
            Operation::Open => distribution::recover_for_editor(request),
            Operation::Check => distribution::check(request),
        }
    })
}

/// Verify one prepared member against its current inputs.
///
/// # Errors
/// Returns validation, cancellation or receipt verification failures.
pub fn verify(
    source: &Path,
    level: Option<&str>,
    package: &Path,
    assets: &Path,
    context: &Context,
) -> Result<VerifyReport, Error> {
    context.run(source, level, 1, || {
        super::verify_selected(source, level, package, assets)
    })
}

/// Verify the complete distribution and its member receipts.
///
/// # Errors
/// Returns validation, cancellation or receipt verification failures.
pub fn verify_project(
    source: &Path,
    package: &Path,
    assets: &Path,
    context: &Context,
) -> Result<ProjectVerifyReport, Error> {
    context.run(source, Some("project verification"), 1, || {
        super::verify_project(source, package, assets)
    })
}
