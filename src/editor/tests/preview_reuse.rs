//! Tiny assetless cache regression: presentation reuse, conservative real-edit
//! invalidation and cancellation without replacing the last complete owner.
//! One two-metre room/wall, under 1 MiB and milliseconds; no GPU/full-map solve.
use super::*;

#[test]
fn preview_reuse_obeys_source_material_input_and_cancel_dependencies() -> Result<(), String> {
    let mut level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"tiny","name":"tiny","spawn":{"x":0,"z":0},"rooms":[{"width":2,"depth":2,"height":3}],"walls":[{"x":0,"z":0,"width":2,"depth":0.2}]}"#).map_err(|error|error.to_string())?;
    let catalog = PropCatalog::builtin();
    let mut assets = PropAssets::with_root(std::env::temp_dir().join("places-no-preview-assets"));
    let materials =
        crate::engine::materials::MaterialTable::logical(&level, catalog.assets(), None);
    let mut reuse = reuse::Reuse::default();
    let (initial, initial_reuse, _) =
        reuse.build(&level, &catalog, &mut assets, &materials, "inputs")?;
    assert!(!initial_reuse, "first preparation must compute its data");
    assert!(
        reuse
            .metrics
            .get("key_bytes")
            .and_then(serde_json::Value::as_u64)
            .and_then(|bytes| usize::try_from(bytes).ok())
            .is_some_and(|bytes| bytes
                >= "inputs"
                    .len()
                    .saturating_add(size_of::<serde_json::Value>().saturating_mul(2))),
        "charge the input key and at least the room and wall values even without model batches: {}",
        reuse.metrics
    );
    level.name = "renamed".into();
    let (renamed, metadata_reuse, _) =
        reuse.build(&level, &catalog, &mut assets, &materials, "inputs")?;
    assert!(
        metadata_reuse && Arc::ptr_eq(&initial, &renamed),
        "metadata must share immutable prepared geometry"
    );
    level.walls.first_mut().ok_or("missing wall")?.x = 0.2_f32;
    let (moved, wall_reuse, props) =
        reuse.build(&level, &catalog, &mut assets, &materials, "inputs")?;
    assert!(
        !wall_reuse && props && !Arc::ptr_eq(&initial, &moved),
        "a wall edit must rebuild architecture while retaining unaffected Inspect props"
    );
    let (_, environment_reuse, _) =
        reuse.build(&level, &catalog, &mut assets, &materials, "inputs")?;
    assert!(
        environment_reuse,
        "Inspect and environment share the same unlit geometry"
    );
    let (_, input_reuse, _) =
        reuse.build(&level, &catalog, &mut assets, &materials, "changed bytes")?;
    assert!(
        !input_reuse,
        "model/input changes must invalidate prepared output"
    );
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(true));
    {
        let _scope = crate::engine::resources::enter(Some(
            crate::engine::resources::DecodeBudget::new(cancelled),
        ));
        assert!(
            reuse
                .build(&level, &catalog, &mut assets, &materials, "unpublished")
                .is_err(),
            "cancelled preparation must not commit cache data"
        );
    }
    let (_, retained_reuse, _) =
        reuse.build(&level, &catalog, &mut assets, &materials, "changed bytes")?;
    assert!(
        retained_reuse,
        "cancellation must retain the prior complete cache owner"
    );
    display_owner_is_collectible(&mut reuse, &level, &catalog, &mut assets, &materials)?;
    Ok(())
}

fn display_owner_is_collectible(
    reuse: &mut reuse::Reuse,
    level: &LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    materials: &crate::engine::materials::MaterialTable,
) -> Result<(), String> {
    // Exercise the oversized-scene ownership policy without allocating a large map.
    let displayed = reuse.display_owner_only().ok_or("missing optional owner")?;
    let (shared, live_reuse, _) =
        reuse.build(level, catalog, assets, materials, "changed bytes")?;
    assert!(
        live_reuse && Arc::ptr_eq(&displayed, &shared),
        "an oversized live display must still reuse its exact prepared build"
    );
    drop(shared);
    drop(displayed);
    let (_, expired_reuse, _) = reuse.build(level, catalog, assets, materials, "changed bytes")?;
    assert!(
        !expired_reuse,
        "a cancelled undisplayed large result must expire and recompute"
    );
    Ok(())
}

#[test]
fn lamp_changes_reuse_geometry_only_when_mounts_and_sources_match() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"relight","name":"Relight",
        "spawn":{"x":0,"z":0},"rooms":[{"width":4,"depth":4,"height":3}],
        "ceiling_lights":[{"fixture":"core:fluorescent_panel_01","x":1,"z":1,"emission":0}],
        "props":[{"model":"core:chair","x":2,"z":2,"lights":[{"shape":"point"}]}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    let installed = Stamp::new(&level, true, super::super::EditorPreview::Document)?;
    assert!(
        !installed.can_relight(installed),
        "a reload must recheck assets"
    );
    let draft = Stamp::new(&level, true, super::super::EditorPreview::Draft)?;
    assert!(
        installed.can_relight(draft),
        "apply keeps the published draft"
    );
    let catalog = PropCatalog::builtin();
    let materials =
        crate::engine::materials::MaterialTable::logical(&level, catalog.assets(), None);
    let mut assets = PropAssets::with_root(std::env::temp_dir().join("places-no-preview-assets"));
    let mut reuse = reuse::Reuse::default();
    let (initial, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "inputs")?;
    let fixture = level.ceiling_lights.first_mut().ok_or("missing fixture")?;
    fixture.emission = Some(1.5);
    fixture.range = Some(4.0);
    fixture.enabled = false;
    level
        .props
        .first_mut()
        .and_then(|p| p.lights.first_mut())
        .ok_or("missing point")?
        .intensity = Some(0.2);
    let edited = Stamp::new(&level, true, super::super::EditorPreview::Document)?;
    assert!(edited.can_relight(installed));
    assert!(
        !Stamp::new(&level, false, super::super::EditorPreview::Document)?.can_relight(installed)
    );
    let (shared, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "inputs")?;
    assert!(Arc::ptr_eq(&initial, &shared));

    level.ceiling_lights.first_mut().ok_or("missing fixture")?.x = 2.5;
    assert!(!Stamp::new(&level, true, super::super::EditorPreview::Document)?.can_relight(edited));
    let (moved, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "inputs")?;
    assert!(!Arc::ptr_eq(&moved.mesh, &shared.mesh));
    let moved_key = Stamp::new(&level, true, super::super::EditorPreview::Document)?;
    level
        .props
        .first_mut()
        .ok_or("missing prop")?
        .lights
        .clear();
    assert!(
        !Stamp::new(&level, true, super::super::EditorPreview::Document)?.can_relight(moved_key)
    );
    Ok(())
}

/// Protects material-only reuse and global-light invalidation while proving
/// architecture COW cannot mutate the previously displayed scene. One tiny
/// untextured room; under 1 MiB, milliseconds, no shipped map/GPU/transport.
#[test]
fn environment_reuse_tracks_fallbacks_and_architecture() -> Result<(), String> {
    let mut level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"environment-cache","name":"tiny","spawn":{"x":0,"z":0},"rooms":[{"width":2,"depth":2,"height":3}],"props":[{"model":"missing","x":1,"z":1,"occludes":false,"shadow_only":true}]}"#).map_err(|error|error.to_string())?;
    let catalog = PropCatalog::builtin();
    let mut assets = PropAssets::with_root(std::env::temp_dir().join("places-no-preview-assets"));
    let mut reuse = reuse::Reuse::default();
    let materials =
        crate::engine::materials::MaterialTable::logical(&level, catalog.assets(), None);
    let (initial, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "same")?;
    let original = crate::engine::package::mesh::write_mesh(&initial.mesh)?;
    // Keep the exact owner count and X/Z grid while moving hidden geometry.
    // Becoming visible must then emit a fresh fallback in the architecture.
    level.props.first_mut().ok_or("missing prop")?.y = 0.25_f32;
    let (hidden, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "same")?;
    assert!(
        Arc::ptr_eq(&initial.mesh, &hidden.mesh),
        "unchanged architecture must share its allocation"
    );
    let added = level.props.first().ok_or("missing prop")?.clone();
    level.props.push(added);
    let (appended, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "same")?;
    assert!(
        Arc::ptr_eq(&hidden.mesh, &appended.mesh),
        "trailing empty ownership must not invalidate equivalent sampling"
    );
    level.props.first_mut().ok_or("missing prop")?.shadow_only = false;
    let (fallback, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "same")?;
    assert!(
        !Arc::ptr_eq(&initial.mesh, &fallback.mesh),
        "new fallback geometry must invalidate architecture"
    );
    assert_eq!(
        crate::engine::package::mesh::write_mesh(&initial.mesh)?,
        original,
        "the displayed scene is immutable"
    );
    level.props.clear();
    level.global_illuminators.push(serde_json::from_value(serde_json::json!({"id":"sun","kind":"sun","direction":[0_i32,-1_i32,0_i32],"color":[1_i32,1_i32,1_i32],"intensity":0.5_f32})).map_err(|error|error.to_string())?);
    let (changed, _, _) = reuse.build(&level, &catalog, &mut assets, &materials, "same")?;
    assert!(!Arc::ptr_eq(&fallback.mesh, &changed.mesh));
    let weak = Arc::downgrade(&changed);
    drop(changed);
    level.id = "different-world".into();
    let _next = reuse.build(&level, &catalog, &mut assets, &materials, "same")?;
    assert!(
        weak.upgrade().is_none(),
        "inactive-world cache owners must be released"
    );
    Ok(())
}

// Keep the previous build live, just like a displayed scene. Exercise actual
// catalog admission, packing, ray preparation and selection on tiny inputs.
struct PreviewPair {
    catalog: PropCatalog,
    assets: PropAssets,
    textures: TextureCache,
    cache: reuse::Reuse,
    displayed: Option<Arc<LevelBuild>>,
}

impl PreviewPair {
    fn new() -> Self {
        Self {
            catalog: PropCatalog::load_default(),
            assets: PropAssets::load_default(),
            textures: TextureCache::default(),
            cache: reuse::Reuse::default(),
            displayed: None,
        }
    }

    fn run(&mut self, level: &LevelDef, mode: Preview) -> Result<PreparedPreview, String> {
        crate::engine::loader::validate_level(level)?;
        let mut input = level.clone();
        if matches!(
            mode,
            Preview::Edit {
                environment: _,
                kind: _
            }
        ) {
            configure_editor(&mut input);
        }
        let warm = prepare_scene(
            input,
            mode,
            &self.catalog,
            &mut self.assets,
            &mut self.textures,
            &mut self.cache,
        )?;
        let loaded = &warm.loaded;
        let cold = crate::engine::render::build_authoring_preview(
            &loaded.level,
            &self.catalog,
            &mut PropAssets::load_default(),
            &loaded.materials,
        );
        let actual = &warm.build;
        let encoded = crate::engine::package::mesh::write_mesh(&actual.mesh)?;
        let decoded = crate::engine::package::mesh::read_mesh(&encoded)?;
        assert_eq!(
            decoded.index_count, cold.mesh.index_count,
            "retained mesh must cover the fresh floor cells"
        );
        assert!(
            encoded == crate::engine::package::mesh::write_mesh(&cold.mesh)?,
            "retained mesh differs from fresh geometry"
        );
        let slots = |build: &LevelBuild| {
            build
                .batches
                .iter()
                .map(|b| {
                    (
                        b.model.clone(),
                        b.light_control,
                        b.casts_static_lighting,
                        b.bounds,
                        b.source_primitives.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            slots(actual),
            slots(&cold),
            "model, control, shadow, bounds and primitive slots"
        );
        assert!(
            crate::engine::package::props::write_props(&actual.batches)?
                == crate::engine::package::props::write_props(&cold.batches)?,
            "prepared model records disagree"
        );
        let rays = crate::engine::render::PreparedGeometry::new(loaded, &cold, true)?.transport;
        let installed = &warm.geometry.transport;
        assert_eq!(installed.triangle_count(), rays.triangle_count());
        for i in 0..rays.triangle_count() {
            assert_eq!(
                installed.hit_triangle(i),
                rays.hit_triangle(i),
                "transport triangle {i}"
            );
        }
        self.displayed = Some(Arc::clone(actual));
        Ok(warm)
    }
}

const DOCUMENT: Preview = Preview::Edit {
    environment: true,
    kind: super::super::EditorPreview::Document,
};

#[test]
fn warm_free_escalator_rechecks_ground_contact_in_both_directions() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,
        "id":"lift","name":"Lift","spawn":{"x":1,"z":1},
        "rooms":[{"width":14,"depth":14,"height":8}],
        "props":[{"model":"mall:escalator","x":7,"z":7,"occludes":false,
        "escalator":{"placement":"free","rise":0.75},
        "components":[{"component":"animation","clip":"escalator_run","looped":true}]}]}"#,
    )
    .map_err(|e| e.to_string())?;
    let mut pair = PreviewPair::new();
    let mut low = None;
    for (height, retained) in [(0.0_f32, false), (0.2, true), (0.0, false)] {
        level.props.first_mut().ok_or("lane")?.y = height;
        let scene = pair.run(&level, DOCUMENT)?;
        assert!(
            !scene.build.batches.is_empty(),
            "the real lane model must resolve"
        );
        let ray = scene
            .geometry
            .transport
            .intersect([7.0, 0.1, 7.3], [0.0, -1.0, 0.0]);
        assert_eq!(
            ray.is_some_and(|(t, _)| (t - 0.1).abs() < 1.0e-5),
            retained,
            "lower plate coverage at {height} {ray:?}"
        );
        let picked = scene
            .objects
            .iter()
            .find(|pick| pick.id == crate::editor::document::ObjectId::Prop(0))
            .ok_or("lane pick")?;
        let lower = *low.get_or_insert(picked.bounds.min[1]);
        assert!(
            (picked.bounds.min[1] - lower - height).abs() < 1.0e-5,
            "actual moving pick bounds {:?}",
            picked.bounds
        );
    }
    Ok(())
}

#[test]
fn warm_cabinet_replans_only_dependent_conduits() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"panel","name":"Panel",
        "spawn":{"x":3,"z":2},"rooms":[{"width":4,"depth":4,"height":2.6}],
        "walls":[{"x":0,"z":0.8,"width":4,"depth":0.198,"height":2.6}],
        "props":[{"model":"maintenance:electrical_panel","solid":true,"electrical_panel":{},"components":[{"component":"interactable"}],"x":1,"y":1.5,"z":1}]
    }"#).map_err(|e|e.to_string())?;
    let mut pair = PreviewPair::new();
    let mut cabinet = None;
    for (height, conduits) in [(2.6_f32, 3_usize), (2.0, 0), (2.6, 3)] {
        level.walls.first_mut().ok_or("backing")?.height = Some(height);
        let scene = pair.run(&level, DOCUMENT)?;
        let batches = &scene.build.batches;
        let body = batches
            .iter()
            .find(|b| b.model == crate::engine::electrical_panel::BODY)
            .ok_or("cabinet")?;
        assert_eq!(
            batches
                .iter()
                .filter(
                    |b| crate::engine::electrical_panel::CONDUIT_PARTS.contains(&b.model.as_str())
                )
                .count(),
            conduits
        );
        if let Some(indices) = &cabinet {
            assert!(
                Arc::ptr_eq(indices, &body.indices),
                "reuse unchanged cabinet batch"
            );
        }
        cabinet = Some(Arc::clone(&body.indices));
    }
    for part in crate::engine::electrical_panel::asset_paths() {
        assert!(
            pair.cache.inputs.contains(part),
            "a document reload must recheck {part}"
        );
    }
    Ok(())
}

#[test]
fn warm_magazine_switches_between_static_edit_and_collectible_test() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"item","name":"Item",
        "spawn":{"x":1,"z":1},"rooms":[{"width":4,"depth":4,"height":3}],
        "tools":{"pistol":true},"props":[{"model":"core:starter_pistol_magazine","x":2,"z":2,"solid":false}]
    }"#).map_err(|e|e.to_string())?;
    let mut pair = PreviewPair::new();
    for (mode, count) in [(DOCUMENT, 1_usize), (Preview::Test, 0), (DOCUMENT, 1)] {
        let scene = pair.run(&level, mode)?;
        let static_count = scene
            .build
            .batches
            .iter()
            .filter(|b| b.model == crate::engine::rules::pistol::MAGAZINE_MODEL)
            .count();
        let pickups = scene
            .loaded
            .level
            .props
            .iter()
            .filter(|p| crate::engine::rules::pistol::is_pickup(&scene.loaded.level, p))
            .count();
        assert_eq!(static_count, count);
        assert_eq!(
            static_count.saturating_add(pickups),
            1,
            "one owner for the magazine"
        );
    }
    level.props.clear();
    assert!(
        pair.run(&level, DOCUMENT)?.build.batches.is_empty(),
        "removal erases the static copy"
    );
    Ok(())
}

#[test]
fn fitted_lane_follows_the_source_model_across_reloads() -> Result<(), String> {
    use crate::engine::package::{DependencyKind, PackageDependency};
    let prop: crate::engine::level::PropDef = serde_json::from_str(
        r#"{
        "model":"mall:escalator","x":7,"z":7,
        "escalator":{"placement":"free","rise":0.75}
    }"#,
    )
    .map_err(|e| e.to_string())?;
    let mut assets = PropAssets::load_default();
    let path = PropCatalog::load_default()
        .get(&prop.model)
        .model
        .ok_or("escalator")?;
    let (bytes, sha256) = crate::engine::package::dependencies::identity(
        assets.root().ok_or("root")?,
        &path,
        DependencyKind::Model,
    )?;
    let mut dependency = PackageDependency {
        kind: DependencyKind::Model,
        bytes,
        sha256,
        path: path.clone(),
    };
    assets.synchronize_dependencies(std::slice::from_ref(&dependency));
    let shown = assets.resolve_placement(&path, &prop)?;
    assets.synchronize_dependencies(std::slice::from_ref(&dependency));
    assert!(
        Arc::ptr_eq(&shown, &assets.resolve_placement(&path, &prop)?),
        "an unchanged source keeps the fitted model"
    );
    // Simulate a new input revision while the first scene owns its fit.
    dependency.sha256 = "a".repeat(64);
    assets.synchronize_dependencies(&[dependency]);
    assert!(
        !Arc::ptr_eq(&shown, &assets.resolve_placement(&path, &prop)?),
        "the old fit must leave the cache with its source"
    );
    Ok(())
}
