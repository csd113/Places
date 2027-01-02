//! Admit a current ordinary or virtual member against the same captured input.
//! No package is created to seed a rebuild.

use super::{
    build::{MemberPlan, read_build_inputs_from},
    validation::{check_prepared_source, verify_non_world_entries},
};
use std::fs::File;

use crate::engine::package::{PackageReader, world};
use crate::engine::project::ProjectFolder;

#[cfg(unix)]
mod sibling;
#[cfg(unix)]
pub(super) use sibling::stage_current_sibling;

pub(super) fn verify_member(
    reader: &mut PackageReader<File>,
    folder: &ProjectFolder,
    plan: &MemberPlan,
) -> Result<Vec<String>, String> {
    let _budget = crate::engine::resources::batch_member_scope();
    let manifest = world::read_manifest(reader)?;
    let source = &plan.snapshot;
    let level = &source.level;
    if manifest.id != level.id
        || manifest.package_id != source.package_id
        || manifest.package_version != source.package_version
        || manifest.places_version != crate::engine::package::release::PLACES_VERSION
        || manifest.created_by != super::COMPILER_NAME
    {
        return Err("Map identity or compiler target differs".into());
    }
    let previous = read_build_inputs_from(reader, &manifest)?;
    if !previous.matches_preparation(&plan.inputs)
        || manifest.dependencies != plan.dependencies
        || manifest.compiler_fingerprint != plan.fingerprint
    {
        return Err("Prepared inputs or asset dependencies changed".into());
    }

    // Bind the semantic record to this exact prepared source, then stream its
    // declared digest along with the other non-world records below.
    check_prepared_source(&manifest, level)?;
    world::validate_semantics_for_project(&manifest, level, |id| {
        folder
            .manifest()
            .levels
            .iter()
            .any(|declared| declared.id == id)
    })?;
    world::prepared::inspect(reader, &manifest, Some(level), plan.hunt.as_deref())?;
    verify_non_world_entries(reader, &manifest)?;
    super::navigation_cache::cached_warnings(reader, &manifest, level)
}
