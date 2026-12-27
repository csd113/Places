//! Exercise the real CPU Play worker through world readiness. No window,
//! GPU installation or renderer loop is needed for these archive contracts.
use super::{
    BuildCache, Control, LevelEntry, LevelManager, LevelSourceType, PackageKey, PreparedRecords,
    PreparedWorld, PropAssets, Request, Source, prepare_world,
};
use crate::game::app::elevator_cargo::{Ledger, Visit};
use crate::map_compiler::prepared_package::{Package, Scene};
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

    fn load(&mut self, path: &Path) -> Result<PreparedWorld, String> {
        let entry = LevelEntry {
            id: "entry".into(),
            name: "Reader test".into(),
            author: String::new(),
            source_type: LevelSourceType::Installed,
            path: path.into(),
            retained_file: None,
        };
        self.prepare(Source::entry(entry))
    }

    fn prepare(&mut self, source: Source) -> Result<PreparedWorld, String> {
        self.prepare_visit(
            source,
            Visit {
                ledger: Ledger::default(),
                transfer: None,
            },
        )
    }

    fn prepare_visit(&mut self, source: Source, cargo: Visit) -> Result<PreparedWorld, String> {
        let retained = matches!(&source, Source::Retained(_, _));
        let request = Request {
            source,
            cargo,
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
        let inputs = u64::from(!retained || !prepared.cache_hit);
        assert_eq!(counts, [inputs, inputs, u64::from(!prepared.cache_hit)]);
        Ok(prepared)
    }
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
            let world = player.load(&fixture.path)?;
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
        .load_world(&fixture.path, &mut player.assets)
        .err()
        .ok_or("Reused checked inputs for a replaced file")?;
    assert!(error.contains("changed during loading"), "{error}");
    let reopened = player.load(&fixture.path)?;
    assert!(!reopened.cache_hit);
    assert_eq!(reopened.loaded.package_identity, previous);

    // Refresh can find the original records in the LRU or in a displayed
    // world's weak index, or need a fresh decode of the same member.
    let refresh = Source::retained(reopened.loaded.clone());
    for evict in [false, true] {
        if evict {
            player.builds = BuildCache::default();
        }
        let active = player.prepare(refresh.clone())?;
        assert_eq!(active.cache_hit, cfg!(unix));
        assert_eq!(
            std::sync::Arc::ptr_eq(&active.build, &reopened.build),
            cfg!(unix),
            "unaffected visit keeps the original allocation on a cache hit, evict={evict}"
        );
        assert_eq!(active.lease.visit_bytes, 0);
        assert!(
            active.physical.is_none(),
            "a graphics change preserves the live items"
        );
    }
    let fresh = Player::new(&fixture.path).prepare(refresh)?;
    assert!(!fresh.cache_hit, "new worker must reopen the member");
    assert_eq!(
        fresh.loaded.level.prop_instance_ids(),
        reopened.loaded.level.prop_instance_ids()
    );
    assert_eq!(fresh.build.batches.len(), reopened.build.batches.len());
    passenger_refresh(&mut player, &reopened)
}

/// Exercise the same checked member with an in-memory passenger. Neither
/// the cached package nor the destination dependencies declare its model.
fn passenger_refresh(player: &mut Player, source: &PreparedWorld) -> Result<(), String> {
    use crate::game::app::elevator_cargo::visit_controls::incoming_actor;
    let entry = &source.loaded.entry;
    let mut active =
        player.prepare_visit(Source::entry(entry.clone()), incoming_actor(&entry.id)?)?;
    assert!(active.physical.is_some() && active.cargo.has_host(&entry.id));
    let receiver = active
        .characters
        .character("passenger")
        .ok_or("missing passenger")?
        .blood_identity();
    for evict in [false, true] {
        if evict {
            player.builds = BuildCache::default();
        }
        let mut refreshed = player.prepare_visit(
            Source::retained(active.loaded.clone()),
            incoming_actor(&entry.id)?,
        )?;
        assert_eq!(refreshed.cache_hit, cfg!(unix), "evict={evict}");
        assert!(refreshed.physical.is_none());
        assert_eq!(
            refreshed.loaded.level.prop_instance_ids(),
            active.loaded.level.prop_instance_ids()
        );
        refreshed
            .characters
            .inherit_playback_from(&mut active.characters);
        assert_eq!(
            refreshed
                .characters
                .character("passenger")
                .ok_or("refresh")?
                .blood_identity(),
            receiver
        );
        active = refreshed;
    }
    let mut cold = Player::new(&entry.path).prepare_visit(
        Source::retained(active.loaded.clone()),
        incoming_actor(&entry.id)?,
    )?;
    assert!(!cold.cache_hit);
    cold.characters
        .inherit_playback_from(&mut active.characters);
    assert_eq!(
        cold.characters
            .character("passenger")
            .ok_or("cold refresh")?
            .blood_identity(),
        receiver
    );
    assert!(source.characters.character("passenger").is_none());
    Ok(())
}
