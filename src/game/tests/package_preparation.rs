//! Exercise the real CPU Play worker through world readiness. No window,
//! GPU installation or renderer loop is needed for these archive contracts.
use super::{
    BuildCache, Control, LevelEntry, LevelManager, LevelSourceType, LightmapQuality, PackageKey,
    PreparedRecords, PreparedWorld, PropAssets, Request, Source, prepare_world,
};
use crate::game::app::elevator_cargo::{Ledger, Visit};
use crate::map_compiler::prepared_package::{Full, Package, Records, Scene};
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::Weak;

struct Player {
    manager: LevelManager,
    assets: PropAssets,
    builds: BuildCache,
    identities: VecDeque<(PackageKey, Weak<PreparedRecords>)>,
}

impl Player {
    fn new(path: &Path) -> Self {
        Self {
            manager: LevelManager::with_paths(
                path.with_file_name("assets"),
                path.with_file_name("maps"),
                path.with_file_name("imports"),
            ),
            assets: PropAssets::load_default(),
            builds: BuildCache::default(),
            identities: VecDeque::new(),
        }
    }

    fn load(&mut self, path: &Path, lightmaps: LightmapQuality) -> Result<PreparedWorld, String> {
        let entry = LevelEntry {
            id: "entry".into(),
            name: "Reader test".into(),
            author: String::new(),
            source_type: LevelSourceType::Installed,
            path: path.into(),
            retained_file: None,
        };
        let request = Request {
            source: Source::entry(entry),
            lightmaps,
            cargo: Visit {
                ledger: Ledger::default(),
                transfer: None,
            },
            temporary_archive: None,
        };
        let control = Control::new();
        let prepared = prepare_world(
            &mut self.manager,
            request,
            &control,
            &mut self.assets,
            &mut self.builds,
            &mut self.identities,
            0,
        )?
        .ok_or("Unexpected cancellation")?;
        let counts = control.budget.reads.snapshot();
        crate::engine::logging::info(format!(
            "[fixture] semantic reads, catalog parses, mesh reads {counts:?}"
        ));
        assert_eq!(counts, [1, 1, u64::from(!prepared.cache_hit)]);
        Ok(prepared)
    }
}

#[test]
fn play_admits_only_genuine_chartless_geometry() -> Result<(), String> {
    let fixture = Package::new(Scene::Ordinary)?;
    let mut player = Player::new(&fixture.path);
    let path = fixture.path.with_file_name("full.placesmap");
    for case in [
        Full::Chartless,
        Full::MeshAtlas,
        Full::PropAtlas,
        Full::Failed,
    ] {
        Records::read(&fixture.path)?.full(&path, case)?;
        let result = player.load(&path, LightmapQuality::Full);
        if matches!(case, Full::Chartless) {
            assert!(!result?.cache_hit);
        } else {
            let reason = result.err().ok_or("Accepted invalid Full variant")?;
            let expected = if matches!(case, Full::Failed) {
                "worker failed"
            } else {
                "references an atlas"
            };
            assert!(reason.contains(expected), "{case:?} {reason}");
        }
    }
    Ok(())
}

#[test]
fn play_rechecks_same_path_and_reuses_prepared_materials() -> Result<(), String> {
    let fixture = Package::new(Scene::Ordinary)?;
    let mut player = Player::new(&fixture.path);
    let mut previous = None;
    for scene in [Scene::Ordinary, Scene::Override] {
        if matches!(scene, Scene::Override) {
            fixture.build(scene)?;
        }
        for repeat in [false, true] {
            crate::engine::logging::info(format!("[fixture] load {scene:?} repeat={repeat}"));
            let world = player.load(&fixture.path, LightmapQuality::Off)?;
            assert_eq!(world.cache_hit, repeat && cfg!(unix));
            let crate_batch = world
                .build
                .batches
                .iter()
                .find(|batch| batch.model.contains("crate.glb"))
                .ok_or("Missing crate")?;
            assert_eq!(
                crate_batch.model.contains("#materials-"),
                matches!(scene, Scene::Override)
            );
            assert!(
                crate_batch
                    .textures
                    .iter()
                    .any(|image| image.width > 1 && image.height > 1)
            );
            if matches!(scene, Scene::Override) {
                let wallpaper = world
                    .loaded
                    .materials
                    .entry_of("core:wallpaper_yellow_01")
                    .and_then(|material| material.image.as_deref())
                    .ok_or("Expected the resolved override image")?;
                assert!(
                    crate_batch.submeshes.iter().any(|part| {
                        part.texture
                            .and_then(|slot| crate_batch.textures.get(usize::from(slot)))
                            .is_some_and(|image| image.as_ref() == wallpaper)
                    }),
                    "The prepared texture slot must sample the actual override"
                );
            }
            let identity = world
                .loaded
                .package_identity
                .ok_or("Missing package identity")?;
            assert_eq!(previous.as_ref() == Some(&identity), repeat);
            previous = Some(identity);
        }
    }

    // Even a replacement preserving the manifest, length and mtime invalidates
    // the open input pair and any cached prepared records from the prior file.
    let (revision, _) = super::PackageRevision::inspect(&fixture.path, "entry")?;
    let inputs = revision.open_for_play(&fixture.path, "entry")?;
    let replacement = fixture.path.with_file_name("replacement.placesmap");
    let modified = fs::metadata(&fixture.path)
        .and_then(|meta| meta.modified())
        .map_err(|error| error.to_string())?;
    let _bytes = fs::copy(&fixture.path, &replacement).map_err(|error| error.to_string())?;
    fs::OpenOptions::new()
        .write(true)
        .open(&replacement)
        .and_then(|file| file.set_modified(modified))
        .map_err(|error| error.to_string())?;
    fs::rename(replacement, &fixture.path).map_err(|error| error.to_string())?;
    let error = inputs
        .load_variant(&fixture.path, LightmapQuality::Off, &mut player.assets)
        .err()
        .ok_or("Reused checked inputs for a replaced file")?;
    assert!(error.contains("changed during loading"), "{error}");
    let reopened = player.load(&fixture.path, LightmapQuality::Off)?;
    assert!(!reopened.cache_hit);
    assert_eq!(reopened.loaded.package_identity, previous);
    Ok(())
}
