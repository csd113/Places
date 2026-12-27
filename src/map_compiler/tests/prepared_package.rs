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

// In-memory counterparts of compiler admission and the three affected records.
// No archive, map, asset file or navigation bake is required.
struct WallRecords {
    level: crate::engine::level::LevelDef,
    mesh: LevelMesh,
    boxes: Vec<crate::engine::collision::WallAabb>,
    same_mesh: bool,
}

fn wall_records(rooms: &str, walls: &str) -> Result<WallRecords, String> {
    use crate::engine::{loader::PropCatalog, materials::MaterialTable, package::collision};
    let catalog = PropCatalog::from_json_str(
        r#"{"format_version":2,"assets":[
        {"id":"m","display_name":"M","asset_class":"core","asset_type":"material","source":"definition","texture":"tex"},
        {"id":"n","display_name":"N","asset_class":"core","asset_type":"material","source":"definition","texture":"tex"},
        {"id":"tex","display_name":"Sheet","asset_class":"core","asset_type":"texture","source":"file","model":"unused.webp"}
    ]}"#,
    )?;
    let mut level = crate::engine::level::LevelDef::from_json(&format!(
        r#"{{
        "schema":"places-level","format_version":1,"id":"joins","name":"Joins",
        "defaults":{{"floor":"m","ceiling":"m","wall":"m"}},
        "spawn":{{"x":1.5,"z":1}},"rooms":[{rooms}],"walls":[{walls}]}}"#
    ))
    .map_err(|e| e.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let mut ordinary = level.clone();
    compiler::prepare_level(&mut ordinary, catalog.assets(), None);
    let table = MaterialTable::logical(&ordinary, catalog.assets(), None);
    let preview = crate::engine::render::build_level_geometry_with_catalog_and_materials(
        &ordinary, &catalog, &table,
    );
    compiler::admit_build_level(&mut level, &catalog)?;
    let semantics = crate::engine::canonical_json::canonical_json_bytes(&level)?;
    let decoded: crate::engine::level::LevelDef =
        serde_json::from_slice(&semantics).map_err(|e| e.to_string())?;
    crate::engine::loader::validate_level(&decoded)?;
    let mut assets = crate::engine::props::PropAssets::with_root(PathBuf::new());
    let compiled = crate::engine::render::prepare_compiled_level_geometry(
        &level,
        &catalog,
        &mut assets,
        &table,
    )?;
    let mesh = mesh::read_mesh(&mesh::write_mesh(&compiled.mesh)?)?;
    let body = collision::CompiledCollision::from_level(&level);
    let collision = collision::read_collision(&collision::write_collision(&body)?)?;
    assert_eq!(
        collision,
        collision::CompiledCollision::from_level(&decoded)
    );
    Ok(WallRecords {
        level: decoded,
        same_mesh: mesh.ranges == preview.ranges,
        mesh,
        boxes: collision.walls,
    })
}

#[test]
fn admission_preserves_per_section_ceiling_contacts() -> Result<(), String> {
    let WallRecords {
        level,
        mesh: _,
        boxes: walls,
        same_mesh,
    } = wall_records(
        r#"{"x":0,"z":-2,"width":2,"depth":2,"height":3},{"x":1,"z":0.25,"width":5,"depth":2,"height":4}"#,
        r#"{"x":0,"z":0,"width":2,"depth":0.25},{"x":2,"z":0,"width":4,"depth":0.25}"#,
    )?;
    let top = |x: f32| {
        walls
            .iter()
            .filter(|a| a.min_x < x && x < a.max_x && a.min_z < 0.125 && a.max_z > 0.125)
            .map(|a| a.max_y)
            .reduce(f32::max)
    };
    assert_eq!(top(1.5), Some(3.0));
    assert_eq!(top(4.5), Some(4.0));
    assert_eq!(level.walls.len(), 2);
    assert!(same_mesh, "contact coverage changed");
    Ok(())
}

const FLAT_ROOM: &str = r#"{"width":6,"depth":5,"height":4}"#;

#[test]
fn admission_preserves_paint_priority_in_an_overlapping_run() -> Result<(), String> {
    let WallRecords {
        level,
        mesh,
        boxes: _,
        same_mesh,
    } = wall_records(
        FLAT_ROOM,
        r#"
        {"x":0,"z":2,"width":2,"depth":0.25,"material":"m","height":3},
        {"x":2.5,"z":2,"width":1,"depth":0.25,"material":"n","height":3},
        {"x":2,"z":2,"width":2,"depth":0.25,"material":"m","height":3}"#,
    )?;
    let order: Vec<_> = level
        .walls
        .iter()
        .filter_map(|w| w.material.as_deref())
        .collect();
    assert_eq!(order, ["m", "n", "m"]);
    assert!(same_mesh, "ordered paint changed");
    // Both long faces must belong to M at the overlap centre. A vertical
    // strip spanning X=3 on this flat host covers the same constant height.
    for z in [2.0_f32, 2.25] {
        let owners: Vec<_> = mesh
            .ranges
            .iter()
            .filter(|r| r.key.kind == SurfaceKind::Wall)
            .filter(|r| {
                r.indices.as_chunks::<3>().0.iter().any(|tri| {
                    let vs = tri.map(|i| r.vertices.get(usize::from(i)).map(|v| v.pos));
                    let [Some(a), Some(b), Some(c)] = vs else {
                        return false;
                    };
                    [a, b, c].iter().all(|v| (v[2] - z).abs() < 1.0e-5)
                        && a[0].min(b[0]).min(c[0]) <= 3.0
                        && a[0].max(b[0]).max(c[0]) >= 3.0
                        && a[1].max(b[1]).max(c[1]) > a[1].min(b[1]).min(c[1])
                })
            })
            .map(|r| r.key.material)
            .collect();
        assert_eq!(owners, [0_u32]);
    }
    Ok(())
}

#[test]
fn admission_keeps_an_exact_clear_run_and_respects_authored_gaps() -> Result<(), String> {
    for (join, removed) in [("3", 1_usize), ("3.00005", 0)] {
        let WallRecords {
            mut level,
            mesh,
            boxes,
            same_mesh,
        } = wall_records(
            FLAT_ROOM,
            &format!(
                r#"
            {{"x":1,"z":2,"width":2,"depth":0.25,"height":3}},
            {{"x":{join},"z":2,"width":2,"depth":0.25,"height":3}}"#
            ),
        )?;
        assert_eq!(level.walls.len(), 2);
        assert_eq!(boxes.len(), 2);
        if removed == 1 {
            assert!(
                !mesh
                    .triangles_for(SurfaceKind::Wall)
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .any(|triangle| triangle.iter().all(|v| (v.pos[0] - 3.0).abs() < 1.0e-6)),
                "joined face must not leave a cap in the middle"
            );
        }
        assert_eq!(compiler::source::stitch_wall_sections(&mut level), removed);
        assert!(same_mesh, "visible run changed");
    }
    Ok(())
}

fn ceiling_vent() -> Result<crate::engine::level::LevelDef, String> {
    crate::engine::level::LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"vent","name":"Vent",
        "spawn":{"x":1,"z":1},
        "rooms":[{"width":8,"depth":4,"height":3,"ceiling_material":"core:ceiling_panel_01","ceiling_tile_rotation_degrees":90},
                 {"width":8,"z":4,"depth":4,"height":4}],
        "decals":[{"x":3.5,"z":3.5,"width":2,"height":0.4,"surface":"ceiling","align":"ceiling_grid","material":"core:decal_ceiling_vent_01"}]
    }"#).map_err(|e|e.to_string())
}

#[test]
fn check_the_composed_ceiling_vent_at_prepared_admission() -> Result<(), String> {
    let catalog = crate::engine::loader::PropCatalog::load_default();
    let source = ceiling_vent()?;
    // Historically accepted source must stay readable, including for repair.
    let bytes = crate::engine::canonical_json::canonical_json_bytes(&source)?;
    let (_, mut level) = crate::engine::project::source::read_level_source(&bytes)?;
    let admitted = compiler::admit_build_level(&mut level, &catalog);
    let prepared = level.decals.first().ok_or("vent")?;
    assert!(
        (prepared.z - 3.5).abs() < 1.0e-5 && prepared.rotation_degrees.abs() < 1.0e-6,
        "only the centre can be rewritten"
    );
    let materials =
        crate::engine::materials::MaterialTable::logical(&level, catalog.assets(), None);
    let preview = crate::engine::render::build_level_geometry_with_catalog_and_materials(
        &level, &catalog, &materials,
    );
    let positions: Vec<_> = preview
        .ranges
        .iter()
        .filter(|r| r.key.kind == SurfaceKind::Decal)
        .flat_map(|r| r.vertices.iter().map(|v| v.pos))
        .collect();
    assert_eq!(
        positions.len(),
        4,
        "the editable legacy preview retains its selectable quad"
    );
    for (z, y) in [(2.5_f32, 3.0_f32), (4.5, 4.0)] {
        assert_eq!(
            positions
                .iter()
                .filter(|p| (p[2] - z).abs() < 1.0e-5
                    && (p[1] - (y - crate::engine::render::DECAL_SURFACE_OFFSET_M)).abs() < 1.0e-5)
                .count(),
            2
        );
    }
    assert!(
        admitted.is_err_and(|e| e.contains("Decal 0") && e.contains("height change")),
        "the composed receiver crosses the step"
    );
    Ok(())
}

#[test]
fn valid_prepared_ceiling_vent_is_not_rejected_for_a_raw_step() -> Result<(), String> {
    let catalog = crate::engine::loader::PropCatalog::load_default();
    let mut level = ceiling_vent()?;
    level.decals.first_mut().ok_or("vent")?.rotation_degrees = 90.0;
    let bytes = crate::engine::canonical_json::canonical_json_bytes(&level)?;
    let (_, mut prepared) = crate::engine::project::source::read_level_source(&bytes)?;
    compiler::admit_build_level(&mut prepared, &catalog)?;
    crate::engine::loader::validate_level(&prepared)?;
    compiler::prepare_level(&mut prepared, catalog.assets(), None);
    let vent = prepared.decals.first().ok_or("vent")?;
    assert!(
        (prepared.ceiling_decal_rotation(vent) - 180.0).abs() < 1.0e-6
            && (vent.rotation_degrees - 90.0).abs() < 1.0e-6,
        "no accumulation on a second preparation"
    );
    Ok(())
}

#[test]
fn ceiling_vent_checks_the_snapped_centre_and_five_centimetre_limit() -> Result<(), String> {
    let catalog = crate::engine::loader::PropCatalog::load_default();
    for (raw_z, height, base, step, fits) in [
        (3.1_f32, 1.2_f32, 3.0_f32, 0.051_f32, false),
        (3.1, 1.2, 3.0, 0.049, true),
        (3.1, 1.2, 3.0, 0.05, true),
        (3.1, 1.2, 4.0, 0.05, true),
        (3.1, 1.2, 4.0, 4.05_f32.next_up() - 4.0, false),
        (3.9, 0.4, 3.0, 1.0, true),
    ] {
        let mut level = ceiling_vent()?;
        let first = level.rooms.first_mut().ok_or("first room")?;
        first.ceiling_tile_rotation_degrees = None;
        first.height = base;
        level.rooms.last_mut().ok_or("second room")?.height = base + step;
        let vent = level.decals.first_mut().ok_or("vent")?;
        vent.z = raw_z;
        vent.height = height;
        let bytes = crate::engine::canonical_json::canonical_json_bytes(&level)?;
        let (_, mut prepared) = crate::engine::project::source::read_level_source(&bytes)?;
        let result = compiler::admit_build_level(&mut prepared, &catalog);
        assert!(
            (prepared.decals.first().ok_or("prepared")?.z - 3.5).abs() < 1.0e-6,
            "actual 1 m grid snap"
        );
        assert_eq!(
            result.is_ok(),
            fits,
            "{raw_z} -> 3.5, step {step} {result:?}"
        );
    }
    Ok(())
}
