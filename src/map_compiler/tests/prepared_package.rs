//! One editor starter with a single crate supplies real semantics, provenance,
//! collision and navigation. Only the prepared records under test are replaced.
//! Static preparation needs neither an atlas solve nor a graphics device.
use super::Fixture;
use crate::editor::document::Document;
use crate::engine::package::{self, PackageEntry, hash, mesh, props, world};
use crate::engine::quality::LightmapQuality;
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
            variants: vec![LightmapQuality::Off],
            workers: 1,
            force: true,
            compact: false,
            capture_probes: true,
        })?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Full {
    Chartless,
    MeshAtlas,
    PropAtlas,
    Failed,
}

pub struct Records {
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
            let bytes = compiler::read_declared_entry(&mut reader, &manifest, entry)?;
            drop(entries.insert(entry.name.clone(), bytes));
        }
        let variant = manifest.variant("off").ok_or("Missing Static")?;
        let batches = props::read_props(&package::shared_props::read_record(
            &mut reader,
            &variant.entries.props,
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

    pub fn full(mut self, path: &Path, case: Full) -> Result<(), String> {
        let mut batches = std::mem::take(&mut self.batches);
        let mut mesh = triangle();
        let receiver = match case {
            Full::MeshAtlas => mesh
                .ranges
                .first_mut()
                .and_then(|range| range.vertices.first_mut()),
            Full::PropAtlas => batches
                .first_mut()
                .and_then(|batch| batch.vertices.make_mut().first_mut()),
            Full::Chartless | Full::Failed => None,
        };
        if matches!(case, Full::MeshAtlas | Full::PropAtlas) {
            let vertex = receiver.ok_or("Missing receiver")?;
            *vertex = Vertex::lightmapped(vertex.pos, vertex.color, vertex.uv, [0; 2], 0);
        }
        let mut variant = self
            .manifest
            .variant("off")
            .ok_or("Missing Static")?
            .clone();
        variant.lightmap_quality = "full".into();
        variant.quality_profile = "full".into();
        variant.lightmap_failure = Some(
            if matches!(case, Full::Failed) {
                "worker failed"
            } else {
                package::NO_LIGHTMAP_CHARTS
            }
            .into(),
        );
        variant.entries.mesh = self.add("mesh", mesh::write_mesh(&mesh)?);
        variant.entries.props = self.add("props", props::write_props(&batches)?);
        self.manifest.variants = vec![variant];
        self.write(path)
    }

    fn enlarge(&mut self, alternate: bool, geometry: Geometry) -> Result<String, String> {
        // Keep the other bank well below the requested charge. The real crate
        // and fixture share a larger factored stream in the untouched control.
        let mut batch = self.batches.pop().ok_or("Missing prop batch")?;
        let range = triangle().ranges.pop().ok_or("Missing triangle")?;
        batch.vertices = range.vertices.into();
        batch.indices = range.indices.into();
        batch.bounds = range.bounds;
        batch.submeshes.truncate(1);
        let part = batch.submeshes.first_mut().ok_or("Missing submesh")?;
        part.first_index = 0;
        part.index_count = 3;
        let small = self.add("props", props::write_props(std::slice::from_ref(&batch))?);
        let name = match geometry {
            Geometry::Mesh => {
                let mut mesh = triangle();
                let face = mesh.ranges.pop().ok_or("Missing triangle")?;
                mesh.ranges = vec![face; 256];
                mesh.vertex_count = 3 * 256;
                mesh.index_count = 3 * 256;
                self.add("mesh", mesh::write_mesh(&mesh)?)
            }
            Geometry::Props => {
                let bytes = props::write_props(&vec![batch; 256])?;
                self.add("props", bytes)
            }
        };
        let entries = &mut self.manifest.variants.first_mut().ok_or("Static")?.entries;
        let state = entries
            .static_light_off
            .as_mut()
            .ok_or("Missing alternate")?;
        entries.props.clone_from(&small);
        state.props = small;
        let target = match (alternate, geometry) {
            (true, Geometry::Mesh) => &mut state.mesh,
            (true, Geometry::Props) => &mut state.props,
            (false, Geometry::Mesh) => &mut entries.mesh,
            (false, Geometry::Props) => &mut entries.props,
        };
        target.clone_from(&name);
        Ok(name)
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
fn prepared_package_switchable_banks_reserve_before_parsing() -> Result<(), String> {
    use crate::engine::props::PropAssets;
    use crate::engine::resources::{DecodeBudget, enter};

    let fixture = Package::new(Scene::Circuit)?;
    let path = fixture.path.with_file_name("switchable.placesmap");
    for alternate in [false, true] {
        for geometry in [Geometry::Mesh, Geometry::Props] {
            let mut records = Records::read(&fixture.path)?;
            let name = records.enlarge(alternate, geometry)?;
            records.write(&path)?;
            let opened = world::open(&path)?;
            let mut reader = compiler::open_package(&path)?;
            let size = reader.entry_size(&name)?;
            {
                let _scope = enter(Some(DecodeBudget::with_test_limit(size)));
                drop(reader.read_blob(&name, package::MAX_BINARY_BYTES)?);
            }
            let variant = opened.manifest.variant("off").ok_or("Missing Static")?;
            for play in [true, false] {
                let mut check = |limit| {
                    let _scope = enter(Some(DecodeBudget::with_test_limit(limit)));
                    if play {
                        let loaded = world::load_variant(
                            &path,
                            &opened.manifest,
                            LightmapQuality::Off,
                            &mut PropAssets::default(),
                        )?;
                        assert!(loaded.static_light_off.is_some());
                        Ok(())
                    } else {
                        world::validate_cached_lighting(&mut reader, &opened.manifest, variant)
                    }
                };
                let reason = check(size)
                    .err()
                    .ok_or("Parser skipped the requested reservation")?;
                assert!(
                    reason.contains(&format!("allocation {} bytes", size.saturating_mul(2))),
                    "alternate={alternate} play={play} {geometry:?} {reason}"
                );
                check(64 * 1024 * 1024)?;
            }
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

fn check_admission(
    path: &Path,
    quality: LightmapQuality,
    failure: Option<&str>,
    inspectable: bool,
) -> Result<(), String> {
    let opened = world::open(path)?;
    let manifest = &opened.manifest;
    let inputs = compiler::read_build_inputs(path, manifest)?;
    let validation = compiler::validate(path).err();
    let current = compiler::verify_prepared_entries(path, manifest).err();
    let reuse = compiler::reuse_prepared_lighting(
        path,
        manifest
            .lighting_fingerprint
            .as_deref()
            .ok_or("Missing fingerprint")?,
        &opened.level,
        &[quality],
        &inputs,
        &mut Vec::new(),
    )
    .err();
    let play = world::load_variant(
        path,
        manifest,
        quality,
        &mut crate::engine::props::PropAssets::load_default(),
    )
    .err();
    assert_eq!(reuse.is_some(), failure.is_some(), "reuse {reuse:?}");
    for (name, result, expected) in [
        ("validate", validation, failure.filter(|_| !inspectable)),
        ("currentness", current, failure),
        ("Play", play, failure),
    ] {
        assert!(
            match (&result, expected) {
                (None, None) => true,
                (Some(error), Some(reason)) => error.contains(reason),
                _ => false,
            },
            "{name} returned {result:?}, expected {expected:?}"
        );
    }
    Ok(())
}

#[test]
fn prepared_package_chartless_agreement() -> Result<(), String> {
    let fixture = Package::new(Scene::Ordinary)?;
    let path = fixture.path.with_file_name("full.placesmap");
    for case in [
        Full::Chartless,
        Full::Failed,
        Full::MeshAtlas,
        Full::PropAtlas,
    ] {
        Records::read(&fixture.path)?.full(&path, case)?;
        let error = match case {
            Full::Chartless => None,
            Full::Failed => Some("worker failed"),
            Full::MeshAtlas | Full::PropAtlas => Some("references an atlas"),
        };
        check_admission(
            &path,
            LightmapQuality::Full,
            error,
            matches!(case, Full::Failed),
        )?;
    }
    Ok(())
}

#[test]
fn switchable_state_rejects_invalid_fixture_and_model_references() -> Result<(), String> {
    let fixture = Package::new(Scene::Circuit)?;
    check_admission(&fixture.path, LightmapQuality::Off, None, false)?;
    let path = fixture.path.with_file_name("changed.placesmap");
    let mut edited = Records::read(&fixture.path)?;
    edited
        .manifest
        .variants
        .first_mut()
        .and_then(|variant| variant.entries.static_light_off.as_mut())
        .ok_or("Missing alternate state")?
        .fixtures = vec![98];
    edited.write(&path)?;
    check_admission(&path, LightmapQuality::Off, Some("missing fixture"), false)?;

    let mut changed = Records::read(&fixture.path)?;
    let mut batch = changed.batches.pop().ok_or("Missing prop batch")?;
    batch.model = "shared/props/unexpected.glb".into();
    let name = changed.add("props", props::write_props(&[batch])?);
    changed
        .manifest
        .variants
        .first_mut()
        .and_then(|variant| variant.entries.static_light_off.as_mut())
        .ok_or("Missing alternate state")?
        .props = name;
    changed.write(&path)?;
    check_admission(&path, LightmapQuality::Off, Some("unexpected model"), false)
}

#[test]
fn writer_capabilities_admit_shared_geometry_and_protect_level_features() -> Result<(), String> {
    let fixture = Package::new(Scene::Circuit)?;
    let opened = world::open(&fixture.path)?;
    let reader = compiler::open_package(&fixture.path)?;
    let manifest = opened.manifest;
    for name in [
        "zip-zstd-v1",
        "geometry",
        "props-shared-streams",
        "static-light-state-v1",
        "light-circuits-v1",
    ] {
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
    let mut no_state = manifest;
    no_state
        .required_capabilities
        .retain(|flag| flag != "static-light-state-v1");
    assert!(no_state.validate(reader.names()).is_err());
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
    let name = "other.json";
    records.manifest.entries.push(PackageEntry {
        name: name.into(),
        role: String::new(),
        bytes: 2,
        sha256: hash::sha256_hex(b"{}"),
    });
    drop(records.entries.insert(name.into(), b"[]".to_vec()));
    records.write(&fixture.path)?;
    let manifest = world::inspect(&fixture.path)?;
    for error in [
        compiler::validate(&fixture.path).err(),
        compiler::verify_prepared_entries(&fixture.path, &manifest).err(),
    ] {
        let message = error.ok_or("Unused damaged record passed integrity")?;
        assert!(
            message.contains(name) && message.contains("hash"),
            "{message}"
        );
    }
    Ok(())
}

#[test]
fn cancelling_inspection_before_props_releases_the_entire_budget() -> Result<(), String> {
    use crate::engine::resources::{self, DecodeBudget};
    use std::sync::{Arc, atomic::Ordering};
    // The project fixture uses a bounded 16 MiB Zstd window.
    const LIMIT: u64 = 32 * 1024 * 1024;

    let fixture = Fixture::new()?;
    let path = super::project_archive::project_for_publication(&fixture.0)?;
    let mut reader = compiler::open_package(&path)?;
    let manifest = world::read_manifest(&mut reader)?;
    let variant = manifest.variant("off").ok_or("Missing Static")?;
    let budget = DecodeBudget::with_test_limit(LIMIT);
    let _scope = resources::enter(Some(Arc::clone(&budget)));
    let error = world::prepared::inspect_with(
        &mut reader,
        &manifest,
        variant,
        |_| budget.cancelled.store(true, Ordering::Release),
        |_, _| (),
    )
    .err()
    .ok_or("Inspection ignored cancellation")?;
    assert!(error.contains("cancelled"), "{error}");
    assert_eq!(
        budget.decoded.load(Ordering::Acquire),
        reader.entry_size(&variant.entries.mesh)?
    );
    budget.cancelled.store(false, Ordering::Release);
    drop(resources::allocation(
        usize::try_from(LIMIT).map_err(|e| e.to_string())?,
    )?);
    Ok(())
}
