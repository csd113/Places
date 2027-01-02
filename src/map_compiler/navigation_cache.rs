//! Navigation reuse follows physical authoring inputs, independently of light
//! quality, project menus and final archive encoding. No unverified cache data
//! can enter a package. A failed cache check prepares navigation from source.
use super::{
    BuildRequest,
    build::{BlobMap, BlobRecord, insert_record},
    navigation::NavBakeReport,
    validation::{open_package, read_declared_entry, verify_declared_entries},
};
use crate::engine::level::LevelDef;
use crate::engine::package::{
    PackageReader,
    collision::CompiledCollision,
    manifest::Manifest,
    navigation::{self, NavGrid},
};
use crate::engine::package::{hash::sha256_checked, world::read_manifest};
use serde::{Deserialize, Serialize};

pub(super) const ENTRY: &str = "navigation-inputs.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cached {
    fingerprint: String,
    report: NavBakeReport,
    warnings: Vec<String>,
}

/// The exact bytes bound to the navigation identity go into the world.
pub(super) struct Prepared {
    pub bytes: Vec<u8>,
    pub inputs: Vec<u8>,
    pub solids: CollisionRecords,
}

pub(super) struct CollisionRecords {
    axis: BlobRecord,
    directed: Option<BlobRecord>,
}

impl CollisionRecords {
    fn encode(level: &LevelDef, collision: &CompiledCollision) -> Result<Self, String> {
        let (axis, directed) = crate::engine::package::collision::write_records(collision)?;
        if directed.is_none() != level.wall_segments.is_empty() {
            return Err("Directed wall collision is incomplete".into());
        }
        let record = |bytes: Vec<u8>, role: &str| -> Result<BlobRecord, String> {
            let sha256 = sha256_checked(&bytes)?;
            Ok(BlobRecord {
                bytes,
                sha256,
                role: role.to_owned(),
            })
        };
        Ok(Self {
            axis: record(axis, "collision")?,
            directed: directed
                .map(|data| record(data, crate::engine::package::manifest::ORIENTED_COLLISION))
                .transpose()?,
        })
    }

    fn hashes(&self) -> (&str, Option<&str>) {
        (
            &self.axis.sha256,
            self.directed.as_ref().map(|r| r.sha256.as_str()),
        )
    }

    pub(super) fn publish(self, blobs: &mut BlobMap) -> (String, Option<String>) {
        let mut insert = |record: BlobRecord| {
            let name = format!("blobs/{}.{}", record.sha256, record.role);
            insert_record(blobs, name, record.bytes, record.role, record.sha256)
        };
        (insert(self.axis), self.directed.map(insert))
    }
}

fn fingerprint(level: &LevelDef, records: &CollisionRecords) -> Result<String, String> {
    let mut value = serde_json::to_value(level).map_err(|e| e.to_string())?;
    let fields = value
        .as_object_mut()
        .ok_or("Navigation source must be an object")?;
    // Physical structures sampled by collision, floor/ceiling, door portals,
    // water and elevator landings, plus actor placement diagnostics. Retain
    // whole component/geometry definitions conservatively. Script edits also
    // invalidate this stage so future scripted physical policies remain safe.
    fields.retain(|name, _| {
        matches!(
            name.as_str(),
            "id" | "defaults"
                | "rooms"
                | "walls"
                | "wall_segments"
                | "floor_regions"
                | "water"
                | "ramps"
                | "stairs"
                | "half_walls"
                | "columns"
                | "void_walls"
                | "arc_walls"
                | "pillars"
                | "archways"
                | "guardrails"
                | "thresholds"
                | "props"
                | "doors"
                | "elevators"
                | "spawn_templates"
                | "spawn_points"
                | "scripts"
                | "script_sources"
        )
    });
    let (axis, directed) = records.hashes();
    let bytes = crate::engine::canonical_json::canonical_json_bytes(&(
        "navigation-stage-v1",
        env!("PLACES_COMPILER_CODE_SHA256"),
        super::navigation::DEFAULT_NAV_CELL_M,
        value,
        axis,
        directed,
    ))?;
    Ok(crate::engine::package::hash::sha256_hex(&bytes))
}

pub(super) fn fits_provenance_record(bytes: usize) -> bool {
    u64::try_from(bytes).is_ok_and(|length| length <= crate::engine::package::MAX_MANIFEST_BYTES)
}

fn read_current<R: std::io::Read + std::io::Seek>(
    reader: &mut PackageReader<R>,
    manifest: &Manifest,
    fingerprint: &str,
    solids: &CollisionRecords,
) -> Result<(Vec<u8>, Cached, NavGrid), String> {
    let hash = |name: &str| manifest.entry(name).map(|r| r.sha256.as_str());
    let (axis, directed) = solids.hashes();
    if hash(&manifest.world.collision) != Some(axis)
        || manifest.world.oriented_collision.as_deref().and_then(hash) != directed
    {
        return Err("Stored collision differs from the navigation inputs".into());
    }
    let entry = manifest.entry(ENTRY).ok_or(
        "Navigation input identity unavailable (oversized diagnostics are omitted by builds)",
    )?;
    if entry.bytes > crate::engine::package::MAX_MANIFEST_BYTES || entry.role != "compiler-inputs" {
        return Err("Invalid navigation input identity record".into());
    }
    let bytes = read_declared_entry(reader, entry)?;
    let cached: Cached = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if cached.fingerprint != fingerprint {
        return Err("Navigation inputs changed".into());
    }
    let grid_bytes = reader.read_blob(
        &manifest.world.navigation,
        crate::engine::package::MAX_NAVIGATION_BYTES,
    )?;
    let grid = navigation::read_navigation(&grid_bytes)?;
    validate_report(&cached.report, &grid)?;
    Ok((grid_bytes, cached, grid))
}

/// Compares every persisted diagnostic count to the decoded grid. The worker
/// count is local to the original bake and is deliberately absent on disk.
pub(super) fn validate_report(report: &NavBakeReport, grid: &NavGrid) -> Result<(), String> {
    if report.cell_m.to_bits() != grid.cell_m.to_bits()
        || report.cells_x != grid.cells_x
        || report.cells_z != grid.cells_z
        || report.surface_cells != grid.cell_count()
        || report.portals != grid.portals.len()
        || report.walkable_cells.len() != grid.classes.len()
        || report.regions.len() != grid.classes.len()
    {
        return Err(
            "Navigation report disagrees with the decoded grid dimensions, portals or classes"
                .into(),
        );
    }
    // The decoder checks each walkable bit against its region label. Count
    // only real nodes, excluding mask-byte padding.
    for (class, labels) in grid.region.iter().enumerate() {
        let mut regions = std::collections::BTreeSet::new();
        let mut walkable = 0_usize;
        for chunk in labels.chunks(4096) {
            super::progress::check_cancelled()?;
            for label in chunk
                .iter()
                .copied()
                .filter(|label| *label != navigation::NO_REGION)
            {
                walkable = walkable.saturating_add(1);
                let _inserted = regions.insert(label);
            }
        }
        if report.walkable_cells.get(class).copied() != Some(walkable)
            || report
                .regions
                .get(class)
                .and_then(|count| usize::try_from(*count).ok())
                != Some(regions.len())
        {
            return Err(format!(
                "Navigation report disagrees with the decoded walkable or region count for class {class}"
            ));
        }
    }
    Ok(())
}

/// Requires current typed provenance. A legal omission takes the ordinary
/// build path, which can recompute the diagnostics and omit the record again.
pub(super) fn cached_warnings<R: std::io::Read + std::io::Seek>(
    reader: &mut crate::engine::package::PackageReader<R>,
    manifest: &crate::engine::package::manifest::Manifest,
    level: &LevelDef,
) -> Result<Vec<String>, String> {
    let solids = CollisionRecords::encode(level, &CompiledCollision::from_level(level))?;
    let (_, cached, _grid) =
        read_current(reader, manifest, &fingerprint(level, &solids)?, &solids)?;
    Ok(cached.warnings)
}

pub(super) fn prepare(
    request: &BuildRequest,
    exported: Option<&std::path::Path>,
    level: &LevelDef,
    hunt: Option<&crate::engine::prop_hunt::Forms>,
    warnings: &mut Vec<String>,
    decisions: &mut Vec<super::CacheDecision>,
) -> Result<Prepared, String> {
    let collision = CompiledCollision::from_level(level);
    let solids = CollisionRecords::encode(level, &collision)?;
    let fingerprint = fingerprint(level, &solids)?;
    if !request.force {
        for path in std::iter::once(request.out.as_path()).chain(exported) {
            let result = (|| {
                let mut reader = open_package(path)?;
                crate::engine::package::project::select(&mut reader, Some(&level.id))?;
                let manifest = read_manifest(&mut reader)?;
                let current = read_current(&mut reader, &manifest, &fingerprint, &solids)?;
                verify_declared_entries(path, &manifest)?;
                Ok::<_, String>(current)
            })();
            if let Ok((bytes, cached, grid)) = result {
                if let Some(forms) = hunt {
                    let mesh = crate::engine::nav::NavMesh::from_record(grid)?;
                    forms.validate_routes(level, &collision, &mesh)?;
                }
                crate::engine::level::zombie_horde::validate_navigation_bytes(
                    level, &collision, &bytes,
                )?;
                warnings.extend(cached.warnings.iter().cloned());
                let provenance = serde_json::to_vec(&cached).map_err(|e| e.to_string())?;
                decisions.push(super::CacheDecision {
                    stage: "navigation".into(),
                    status: "hit".into(),
                    reasons: vec![
                        "Physical inputs, compiler identity and declared records verified".into(),
                    ],
                });
                return Ok(Prepared {
                    bytes,
                    inputs: provenance,
                    solids,
                });
            }
        }
    }
    decisions.push(super::CacheDecision {
        stage: "navigation".into(),
        status: if request.force { "bypass" } else { "miss" }.into(),
        reasons: vec!["Navigation input identity unavailable or changed".into()],
    });
    let mut navigation_warnings = Vec::new();
    let (mesh, report) = super::prepare_navigation(
        level,
        &collision,
        request.workers.min(super::MAX_WORKERS),
        &mut navigation_warnings,
    )?;
    drop(crate::engine::level::zombie_horde::resolve_routes(
        level, &collision, &mesh,
    )?);
    if let Some(forms) = hunt {
        forms.validate_routes(level, &collision, &mesh)?;
    }
    let bytes = navigation::write_navigation(mesh.grid())?;
    let provenance = serde_json::to_vec(&Cached {
        fingerprint,
        report,
        warnings: navigation_warnings.clone(),
    })
    .map_err(|e| e.to_string())?;
    warnings.extend(navigation_warnings);
    Ok(Prepared {
        bytes,
        inputs: provenance,
        solids,
    })
}
