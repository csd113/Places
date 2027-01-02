//! Verifies a Final Build snapshot before distribution can spool its records.
use std::fs::File;

use crate::engine::package::{PackageReader, archive, project};
use crate::engine::project::{ProjectFolder, ProjectLevel};
use crate::map_compiler::{self as compiler, build::MemberPlan, progress};

pub(in crate::map_compiler) struct VerifiedSibling {
    pub(in crate::map_compiler) reader: PackageReader<File>,
    pub(in crate::map_compiler) warnings: Vec<String>,
}

pub(in crate::map_compiler) fn stage_current_sibling(
    folder: &ProjectFolder,
    member: &ProjectLevel,
    plan: &MemberPlan,
    staging: &archive::OwnedStaging,
) -> Result<Option<VerifiedSibling>, String> {
    let sibling = compiler::package_path_for(&folder.root().join(member.source.as_str()));
    // Opening every ancestor can request directory access even when this
    // optional build is absent. A metadata miss can only trigger a fresh build.
    if std::fs::symlink_metadata(&sibling)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        progress::check_cancelled()?;
        return Ok(None);
    }
    let result = (|| {
        progress::stage(format!(
            "snapshotting Final Build sibling for {}",
            member.id
        ));
        let file = archive::snapshot_ordinary_file(
            &sibling,
            staging.directory(),
            &progress::check_cancelled,
        )?;
        progress::stage(format!("verifying Final Build sibling for {}", member.id));
        let mut reader = PackageReader::new(file).map_err(|error| error.to_string())?;
        if reader.contains(project::INDEX) {
            return Err("Expected an ordinary map package".into());
        }
        let warnings = super::verify_member(&mut reader, folder, plan)?;
        Ok::<_, String>(VerifiedSibling { reader, warnings })
    })();
    progress::check_cancelled()?;
    match result {
        Ok(candidate) => Ok(Some(candidate)),
        Err(reason) => {
            crate::engine::logging::info(format_args!(
                "[compiler] Final Build sibling miss for '{}': {reason}",
                member.id
            ));
            Ok(None)
        }
    }
}
