//! One editor starter with a single crate supplies real semantics, provenance,
//! collision and navigation. Only the prepared records under test are replaced.
//! These tiny fixtures exercise a single world through both admission paths.
use super::Fixture;
use crate::editor::document::Document;
use crate::engine::package::{self, PackageEntry, hash, mesh, props, world};
use crate::engine::render::{
    LevelMesh, LevelMeshBatches, LevelMeshRange, SurfaceKey, SurfaceKind, Vertex,
};
use crate::map_compiler::{self as compiler, BuildRequest, Manifest};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug)]
pub enum Scene {
    Ordinary,
    Override,
    Circuit,
}

pub struct Package {
    fixture: Fixture,
    pub path: PathBuf,
}

impl Package {
    pub fn new(scene: Scene) -> Result<Self, String> {
        let fixture = Fixture::new()?;
        let path = fixture.0.join("test.placesmap");
        let package = Self { fixture, path };
        package.build(scene)?;
        Ok(package)
    }

    pub fn build(&self, scene: Scene) -> Result<(), String> {
        let source = self.fixture.0.join("project");
        let mut editor = if source.exists() {
            Document::open(&source)?
        } else {
            Document::create(&source, "entry", "Reader test")?
        };
        let original = editor.raw().clone();
        let mut edited = original.clone();
        let fields = edited.as_object_mut().ok_or("Missing starter")?;
        let mut prop = json!({"model":"core:crate","x":1.0_f32,"z":1.0_f32});
        if matches!(scene, Scene::Override) {
            drop(prop.as_object_mut().ok_or("Missing prop")?.insert(
                "material_overrides".into(),
                json!({"0":"core:wallpaper_yellow_01"}),
            ));
        }
        drop(fields.insert("props".into(), json!([prop])));
        if matches!(scene, Scene::Circuit) {
            drop(fields.insert("tools".into(), json!({"crowbar":true})));
            drop(fields.insert("logic_nodes".into(), json!([{"id":"relay","kind":"latch"}])));
            drop(fields.insert(
                "ceiling_lights".into(),
                json!([{
                    "x":3_u32,"z":3_u32,"fixture":"core:fluorescent_panel_01","id":"panel",
                    "switchable":true,"switch_group":"one","static_switch":"prepared"
                }]),
            ));
        }
        editor.apply_checked_edit(&original, edited)?;
        editor.save_all()?;
        let _report = compiler::build(&BuildRequest {
            source,
            project_level: Some("entry".into()),
            out: self.path.clone(),
            asset_root: crate::engine::paths::assets()?.into(),
            workers: 1,
            force: true,
            compact: false,
        })?;
        Ok(())
    }
}

struct Records {
    manifest: Manifest,
    entries: BTreeMap<String, Vec<u8>>,
    batches: Vec<crate::engine::render::PropMeshBatch>,
}

impl Records {
    pub fn read(path: &Path) -> Result<Self, String> {
        let mut reader = compiler::open_package(path)?;
        let manifest = world::read_manifest(&mut reader)?;
        let mut entries = BTreeMap::new();
        for entry in &manifest.entries {
            let bytes = compiler::read_declared_entry(&mut reader, entry)?;
            drop(entries.insert(entry.name.clone(), bytes));
        }
        let batches = props::read_props(&package::shared_props::read_record(
            &mut reader,
            &manifest.world.props,
        )?)?;
        Ok(Self {
            manifest,
            entries,
            batches,
        })
    }

    fn add(&mut self, role: &str, bytes: Vec<u8>) -> String {
        let name = hash::blob_name(&bytes, &format!(".{role}"));
        if !self.entries.contains_key(&name) {
            self.manifest.entries.push(PackageEntry {
                name: name.clone(),
                role: role.to_string(),
                bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                sha256: hash::sha256_hex(&bytes),
            });
            drop(self.entries.insert(name.clone(), bytes));
        }
        name
    }

    fn enlarge(&mut self, geometry: Geometry) -> Result<String, String> {
        // Replacing a world record must also remove the old declaration.
        let old = self.manifest.world.clone();
        self.manifest
            .entries
            .retain(|entry| entry.name != old.props && entry.name != old.mesh);
        drop(self.entries.remove(&old.mesh));
        drop(self.entries.remove(&old.props));
        let mut batch = self.batches.pop().ok_or("Missing prop batch")?;
        let range = triangle().ranges.pop().ok_or("Missing triangle")?;
        batch.vertices = range.vertices.into();
        batch.indices = range.indices.into();
        batch.bounds = range.bounds;
        batch.submeshes.truncate(1);
        let part = batch.submeshes.first_mut().ok_or("Missing submesh")?;
        part.first_index = 0;
        part.index_count = 3;
        let mut mesh = triangle();
        if matches!(geometry, Geometry::Mesh) {
            let face = mesh.ranges.pop().ok_or("Missing triangle")?;
            mesh.ranges = vec![face; 256];
            mesh.vertex_count = 3 * 256;
            mesh.index_count = 3 * 256;
        }
        let count = if matches!(geometry, Geometry::Props) {
            256
        } else {
            1
        };
        self.manifest.world.mesh = self.add("mesh", mesh::write_mesh(&mesh)?);
        self.manifest.world.props = self.add("props", props::write_props(&vec![batch; count])?);
        Ok(match geometry {
            Geometry::Mesh => self.manifest.world.mesh.clone(),
            Geometry::Props => self.manifest.world.props.clone(),
        })
    }

    // Stored records isolate the parser reservation from the Zstd window.
    fn write(self, path: &Path) -> Result<(), String> {
        let mut writer = zip::ZipWriter::new(fs::File::create(path).map_err(|e| e.to_string())?);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let manifest = ("manifest.json".to_string(), self.manifest.to_json()?);
        for (name, bytes) in self.entries.into_iter().chain([manifest]) {
            writer
                .start_file(name, options)
                .map_err(|e| e.to_string())?;
            writer.write_all(&bytes).map_err(|e| e.to_string())?;
        }
        let _file = writer.finish().map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Geometry {
    Mesh,
    Props,
}

#[test]
fn prepared_world_reserves_before_parsing() -> Result<(), String> {
    use crate::engine::props::PropAssets;
    use crate::engine::resources::{DecodeBudget, enter};

    let fixture = Package::new(Scene::Circuit)?;
    let path = fixture.path.with_file_name("world.placesmap");
    for geometry in [Geometry::Mesh, Geometry::Props] {
        let mut records = Records::read(&fixture.path)?;
        let name = records.enlarge(geometry)?;
        records.write(&path)?;
        let opened = world::open(&path)?;
        let mut reader = compiler::open_package(&path)?;
        let size = reader.entry_size(&name)?;
        {
            let _scope = enter(Some(DecodeBudget::with_test_limit(size)));
            drop(reader.read_blob(&name, package::MAX_BINARY_BYTES)?);
        }
        for play in [true, false] {
            let mut check = |limit| {
                let _scope = enter(Some(DecodeBudget::with_test_limit(limit)));
                if play {
                    let loaded =
                        world::load_world(&path, &opened.manifest, &mut PropAssets::default())?;
                    assert!(!loaded.props.is_empty());
                    Ok(())
                } else {
                    world::prepared::inspect(&mut reader, &opened.manifest)
                }
            };
            let reason = check(size)
                .err()
                .ok_or("Parser skipped the requested reservation")?;
            assert!(
                reason.contains(&format!("allocation {} bytes", size.saturating_mul(2))),
                "play={play} {geometry:?} {reason}"
            );
            check(64 * 1024 * 1024)?;
        }
    }
    Ok(())
}

pub(super) fn triangle() -> LevelMesh {
    LevelMesh {
        ranges: vec![LevelMeshRange {
            key: SurfaceKey::new(SurfaceKind::Floor, 0),
            vertices: [[0.0; 3], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]]
                .map(|position| Vertex::new(position, [1.0; 4], [0.0; 2]))
                .to_vec(),
            indices: vec![0, 1, 2],
            bounds: crate::engine::spatial::Aabb {
                min: [0.0; 3],
                max: [1.0, 0.0, 1.0],
            },
        }],
        batches: LevelMeshBatches::default(),
        vertex_count: 3,
        index_count: 3,
    }
}

#[test]
fn writer_capabilities_admit_shared_geometry_and_protect_level_features() -> Result<(), String> {
    let fixture = Package::new(Scene::Circuit)?;
    let opened = world::open(&fixture.path)?;
    let reader = compiler::open_package(&fixture.path)?;
    let manifest = opened.manifest;
    for name in ["zip-zstd-v1", "geometry", "props", "light-circuits-v1"] {
        assert!(
            manifest
                .required_capabilities
                .iter()
                .any(|flag| flag == name),
            "writer omitted {name}"
        );
    }
    for name in [
        "player-tools-v1",
        crate::engine::entities::logic::CAPABILITY,
    ] {
        let mut missing = manifest.clone();
        missing.required_capabilities.retain(|flag| flag != name);
        let error = world::validate_semantics(&reader, &missing, &opened.level)
            .err()
            .ok_or("Missing semantic capability was accepted")?;
        assert!(error.contains(name), "{error}");
    }
    assert_eq!(manifest.package_format, 3);
    assert_eq!(
        manifest
            .required_capabilities
            .iter()
            .any(|capability| capability == "props-shared-streams"),
        manifest.world.props.ends_with(".props.recipe")
    );
    assert!(manifest.entries.iter().all(|entry| matches!(
        entry.role.as_str(),
        "compiler-inputs"
            | "semantics"
            | "materials"
            | "mesh"
            | "props"
            | "props-shared"
            | "collision"
            | "navigation"
            | "texture"
    )));
    let mut switched = manifest.clone();
    switched.world.props.clone_from(&manifest.world.mesh);
    assert!(switched.validate(reader.names()).is_err());
    let mut extra = serde_json::to_value(&manifest).map_err(|e| e.to_string())?;
    drop(
        extra
            .as_object_mut()
            .ok_or("manifest")?
            .insert("variants".into(), json!([])),
    );
    assert!(serde_json::from_value::<Manifest>(extra).is_err());
    Ok(())
}

#[test]
fn cache_and_verification_reject_inconsistent_gameplay_records() -> Result<(), String> {
    let fixture = Package::new(Scene::Circuit)?;
    let request = BuildRequest {
        source: fixture.fixture.0.join("project"),
        project_level: Some("entry".into()),
        out: fixture.path.clone(),
        asset_root: crate::engine::paths::assets()?.into(),
        workers: 1,
        force: false,
        compact: false,
    };
    assert!(!compiler::build(&request)?.rebuilt);
    for reason in ["semantics differ", "player-tools-v1"] {
        let mut records = Records::read(&fixture.path)?;
        if reason == "player-tools-v1" {
            records
                .manifest
                .required_capabilities
                .retain(|name| name != reason);
        } else {
            records.manifest.name.push_str(" (stale)");
        }
        records.write(&fixture.path)?;
        let report = compiler::verify(&request.source, &fixture.path, &request.asset_root)?;
        assert!(
            !report.current
                && report
                    .differences
                    .iter()
                    .any(|message| message.contains(reason)),
            "{:?}",
            report.differences
        );
        assert!(compiler::build(&request)?.rebuilt);
        assert!(compiler::verify(&request.source, &fixture.path, &request.asset_root)?.current);
    }
    Ok(())
}

#[test]
fn diagnostic_validation_warns_about_dependencies_that_play_requires() -> Result<(), String> {
    let fixture = Package::new(Scene::Ordinary)?;
    let mut records = Records::read(&fixture.path)?;
    let dependency = records
        .manifest
        .dependencies
        .iter_mut()
        .find(|dependency| dependency.kind == package::DependencyKind::Model)
        .ok_or("Missing fixture model")?;
    let name = dependency.path.clone();
    dependency.sha256 = "0".repeat(64);
    records.write(&fixture.path)?;
    let report = compiler::validate(&fixture.path)?;
    assert!(
        !report.dependencies_intact
            && report
                .warnings
                .iter()
                .any(|warning| warning.contains(&name))
    );
    let error = world::open(&fixture.path)
        .err()
        .ok_or("Changed model admitted for Play")?;
    assert!(error.contains(&name), "{error}");
    Ok(())
}

#[test]
fn standalone_inspection_reads_geometry_once_and_checks_unused_records() -> Result<(), String> {
    use crate::engine::resources::{self, DecodeBudget};
    use std::sync::Arc;

    let fixture = Package::new(Scene::Ordinary)?;
    let budget = DecodeBudget::with_test_limit(64 * 1024 * 1024);
    {
        let _scope = resources::enter(Some(Arc::clone(&budget)));
        let report = compiler::validate(&fixture.path)?;
        assert!(report.dependencies_intact);
    }
    assert_eq!(budget.reads.snapshot(), [1, 0, 1]);

    let mut records = Records::read(&fixture.path)?;
    let name = hash::blob_name(b"{}", ".webp");
    records.manifest.entries.push(PackageEntry {
        name: name.clone(),
        role: "texture".into(),
        bytes: 2,
        sha256: hash::sha256_hex(b"{}"),
    });
    drop(records.entries.insert(name.clone(), b"[]".to_vec()));
    records.write(&fixture.path)?;
    let manifest = world::inspect(&fixture.path)?;
    for error in [
        compiler::validate(&fixture.path).err(),
        compiler::verify_prepared_entries(&fixture.path, &manifest).err(),
    ] {
        let message = error.ok_or("Unused damaged record passed integrity")?;
        assert!(
            message.contains(&name) && message.contains("hash"),
            "{message}"
        );
    }
    Ok(())
}
