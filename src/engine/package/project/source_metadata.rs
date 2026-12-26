//! Release identity and content hashes needed by the editor. The superseded
//! format has no runtime representation. Its prepared records are opaque,
//! including during source recovery and destination ownership checks.

use serde::Deserialize;

use super::SourceAdmission;
use crate::engine::package::{
    DependencyKind, MAX_MANIFEST_BYTES, Manifest, PACKAGE_SCHEMA, PackageDependency, PackageEntry,
    PackageReader, archive, manifest, release,
};

#[derive(Deserialize)]
pub(super) struct Member {
    schema: String,
    pub(super) id: String,
    pub(super) package_id: String,
    pub(super) package_version: release::ReleaseVersion,
    pub(super) places_version: String,
    name: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    required_capabilities: Vec<String>,
    pub(super) entries: Vec<PackageEntry>,
    #[serde(default)]
    dependencies: Vec<PackageDependency>,
}

impl Member {
    pub(super) fn read(
        bytes: &[u8],
        names: &[String],
        admission: SourceAdmission,
    ) -> Result<Self, String> {
        if matches!(admission, SourceAdmission::EditorRecovery) && manifest::revision(bytes)? == 2 {
            return Self::previous(bytes, names);
        }
        let current = Manifest::from_json_metadata(bytes, names)?;
        Ok(Self {
            schema: current.schema,
            id: current.id,
            package_id: current.package_id,
            package_version: current.package_version,
            places_version: current.places_version,
            name: current.name,
            author: current.author,
            required_capabilities: current.required_capabilities,
            entries: current.entries,
            dependencies: current.dependencies,
        })
    }

    fn previous(bytes: &[u8], names: &[String]) -> Result<Self, String> {
        let member: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("Invalid project member metadata: {error}"))?;
        if member.schema != PACKAGE_SCHEMA {
            return Err("Unknown project member schema".into());
        }
        for (field, value) in [
            ("id", &member.id),
            ("package_id", &member.package_id),
            ("places_version", &member.places_version),
        ] {
            manifest::validate_identity(field, value, 128)?;
        }
        manifest::validate_display_identity(&member.name, &member.author)?;
        manifest::validate_records(&member.entries, &member.dependencies, names)?;
        if !member.entries.iter().any(|entry| {
            entry.name == "semantics.json"
                && entry.role == "semantics"
                && entry.bytes <= super::super::MAX_SEMANTICS_BYTES
        }) {
            return Err("Missing or invalid member semantics".into());
        }
        for capability in &member.required_capabilities {
            if !manifest::KNOWN_CAPABILITIES.contains(&capability.as_str())
                && !matches!(
                    capability.as_str(),
                    "full-lighting-v1"
                        | "static-light-state-v1"
                        | "lighting"
                        | "lightmaps-hdr"
                        | "lightmaps-compact-v1"
                        | "lightmaps-compact-v2"
                        | "props-shared-streams-v3"
                        | "irradiance-probes"
                        | "probes-hdr"
                )
            {
                return Err(format!(
                    "Unsupported project member capability '{capability}'"
                ));
            }
        }
        Ok(member)
    }

    pub(super) fn uses_embedded_assets(&self) -> bool {
        self.dependencies
            .iter()
            .any(|d| d.kind == DependencyKind::Embedded)
    }
}

/// A matching earlier single-map output can be rebuilt in place. Authenticate
/// every declared record before allowing replacement, without interpreting it.
pub fn previous_output(path: &std::path::Path) -> Result<(String, String), String> {
    let mut reader = PackageReader::new(archive::open_file(path)?).map_err(|e| e.to_string())?;
    if reader.contains(super::INDEX) {
        return Err("Cannot replace a complete project with an ordinary map".into());
    }
    let bytes = reader.read_entry("manifest.json", MAX_MANIFEST_BYTES)?;
    if manifest::revision(&bytes)? != 2 {
        return Err("Unsupported ordinary map revision".into());
    }
    let member = Member::previous(&bytes, reader.names())?;
    release::admit_places_version(&member.places_version)?;
    for entry in &member.entries {
        let (size, digest) = reader.copy_entry_to(
            &entry.name,
            entry.bytes.min(super::super::MAX_TOTAL_BYTES),
            &mut std::io::sink(),
            &crate::engine::resources::checkpoint,
        )?;
        if digest != entry.sha256 || size != entry.bytes {
            return Err(format!("Damaged map output record '{}'", entry.name));
        }
    }
    Ok((member.id, member.package_id))
}
