//! Admit an existing package only after source, dependency and prepared-record checks.

use super::MemberPlan;
use super::identity::{package_input_differences, read_build_inputs};
use crate::engine::package::world;
use crate::map_compiler::validation::{check_prepared_source, inspect, verify_prepared_entries};
use std::path::Path;

pub(super) fn reuse_current(out: &Path, plan: &MemberPlan) -> Result<String, Vec<String>> {
    let MemberPlan {
        snapshot,
        inputs,
        dependencies,
        fingerprint,
        hunt,
    } = plan;
    let level = &snapshot.level;
    if !out.exists() {
        return Err(vec!["no previous package".to_string()]);
    }
    let manifest = inspect(out).map_err(|error| vec![error])?;
    if manifest.package_id != snapshot.package_id
        || manifest.package_version != snapshot.package_version
    {
        return Err(vec![
            "package release metadata differs from authored source".into(),
        ]);
    }
    let previous = read_build_inputs(out, &manifest);
    let differences = package_input_differences(
        previous.as_ref(),
        &manifest,
        inputs,
        dependencies,
        fingerprint,
    );
    if !differences.is_empty() {
        return Err(differences);
    }
    if inputs.compact && !previous.is_ok_and(|provenance| provenance.compact) {
        return Err(vec!["compact delivery encoding requested".into()]);
    }
    check_prepared_source(&manifest, level)
        .and_then(|()| world::validate_member_semantics(&manifest, level))
        .map_err(|reason| vec![reason])?;
    // A fingerprint match is not enough: a package whose declared entry hashes
    // no longer match its bytes (a corrupt or half-written artifact) must be
    // rebuilt, never reused.
    match verify_prepared_entries(out, &manifest, level, hunt.as_deref()) {
        Ok(()) => Ok(format!(
            "{} is current for this source and asset identity",
            out.display()
        )),
        Err(error) => {
            crate::engine::logging::warn(format!(
                "[compiler] rebuilding {}: {error}",
                out.display()
            ));
            Err(vec![format!("package integrity failed: {error}")])
        }
    }
}
