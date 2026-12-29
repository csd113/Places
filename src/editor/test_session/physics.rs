//! Production physics owner prepared off the UI thread for one private test.
use crate::engine::audio::AudioSystem;
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::loader::LoadedLevel;
use crate::engine::physics::{ImpactAudio, ItemWorld, PlayerContext};
use crate::engine::props::PropAssets;
use crate::engine::render::Renderer;
use crate::game::audio::{Handling, prop_cue};
use crate::game::{CollisionWorld, Game};
use glam::Vec3;

#[derive(Default, serde::Serialize)]
pub(super) struct BottleAudioWitness {
    glass: u64,
    shatter: u64,
    replaced: u64,
}

#[derive(Default)]
pub(in crate::editor) struct PreparedPhysics {
    pub(super) world: ItemWorld,
    pub(super) barricades: crate::game::zombie_horde::Barricades,
    pub(super) carry: super::npc_carry::Carry,
    pub(super) bottle_audio: BottleAudioWitness,
    pub(super) authored: Vec<(u64, String, String)>,
    spawns: Vec<(u64, usize, [f32; 3])>,
    trigger_bodies: Vec<crate::engine::physics::ItemTriggerBody>,
}

pub(super) fn player_context(game: &Game) -> PlayerContext {
    game.physical_player_context()
}

impl PreparedPhysics {
    pub(super) fn play_pickup(&self, audio: &mut AudioSystem, key: u64) {
        let handling =
            match placement_identity(&self.authored, key).and_then(|(_, model)| prop_cue(model)) {
                // Keep Pool audio unchanged in editor test sessions.
                Some("prop_duck") => return,
                Some(cue) => Handling::Material(cue),
                None => Handling::Grip,
            };
        handling.play(audio, self.world.body_center(key));
    }

    pub fn prepare(
        loaded: &LoadedLevel,
        collision: &CollisionWorld,
        assets: &mut PropAssets,
    ) -> Result<Self, String> {
        let level = &loaded.level;
        let mut prepared = Self {
            world: ItemWorld::from_level_with_materials(level, &collision.walls, &loaded.materials),
            ..Self::default()
        };
        let surfaces = LevelSurfaces::new(level);
        let ids = level.prop_instance_ids();
        let carry_items: std::collections::BTreeSet<_> = level
            .props
            .iter()
            .flat_map(|prop| &prop.components)
            .filter_map(|component| {
                if let crate::engine::level::ComponentDef::Carry(def) = component {
                    Some(def.item.as_str())
                } else {
                    None
                }
            })
            .collect();
        prepared.world.install_level_fixed_props(
            level,
            &surfaces,
            loaded.catalog.assets(),
            assets,
        )?;
        let movable = level
            .props
            .iter()
            .enumerate()
            .filter(|(_, prop)| prop.is_physics_movable());
        for (index, prop) in movable {
            crate::engine::resources::checkpoint()?;
            let Some(definition) = &prop.physics else {
                continue;
            };
            let (min, max) = crate::engine::props::rigid_model_bounds(
                assets,
                loaded.catalog.assets(),
                &prop.model,
            )?;
            let bounds = (Vec3::from_array(min), Vec3::from_array(max));
            let position = Vec3::new(
                prop.x,
                surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
                prop.z,
            );
            let key = crate::engine::physics::prop_fracture::authored_item_key(index);
            let fitted = loaded
                .catalog
                .assets()
                .fitted_pickup_physics(&prop.model, definition);
            prepared.world.spawn_authored_oriented(
                key,
                &fitted,
                bounds,
                position,
                prop.orientation(),
                prop.scale,
            )?;
            prepared.world.install_breakable(key, prop);
            prepared.spawns.push((key, index, position.to_array()));
            let id = ids.get(index).ok_or("Physical prop identity is missing")?;
            if carry_items.contains(id.as_str()) {
                prepared.carry.register(
                    id.clone(),
                    key,
                    crate::game::app::carry_runtime::OwnedItemReset {
                        definition: fitted.into_owned(),
                        bounds,
                        pose: crate::engine::physics::ItemPose {
                            position,
                            rotation: prop.orientation(),
                        },
                        scale: prop.scale,
                        fracture: crate::engine::physics::prop_fracture::eligible(prop),
                    },
                );
            }
            prepared
                .authored
                .push((key, id.clone(), prop.model.clone()));
        }
        prepared.barricades = crate::game::zombie_horde::Barricades::prepare(
            level,
            loaded.catalog.assets(),
            assets,
            &mut prepared.world,
        )?;
        crate::engine::resources::checkpoint()?;
        Ok(prepared)
    }

    pub(super) fn install(&self, level: &LevelDef, renderer: &mut Renderer) -> Result<(), String> {
        let spawns = self
            .spawns
            .iter()
            .map(|(key, index, position)| {
                Ok((
                    *key,
                    level
                        .props
                        .get(*index)
                        .ok_or("Physical prop disappeared from test snapshot")?,
                    *position,
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        if let Err(index) = renderer.spawn_runtime_props(&spawns) {
            for (key, _, _) in &spawns {
                let _removed = renderer.despawn_runtime_model(*key);
            }
            return Err(format!(
                "Renderer refused physical prop {index} in the private test"
            ));
        }
        if let Err(error) = self.barricades.install_visuals(renderer) {
            let keys: Vec<_> = spawns.iter().map(|(key, _, _)| *key).collect();
            let _removed = renderer.despawn_runtime_models(&keys);
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn step(
        &mut self,
        game: &mut Game,
        seconds: f32,
        renderer: &mut Renderer,
        audio: &mut AudioSystem,
        world_audio: &mut crate::game::audio::WorldAudio,
    ) {
        self.world.sync_water(&game.water);
        self.world.sync_escalators(
            game.entities().escalators(),
            game.entities().escalator_frame_seconds(),
        );
        self.sync_trigger_demand(game);
        self.world.step_with_player_velocity(
            seconds,
            player_context(game),
            game.door_colliders(),
            game.airborne_velocity(),
        );
        if self.world.stats().auto_dropped_held.is_some() {
            game.release_gesture(crate::engine::scene::GestureKind::Drop);
            Handling::Release.play(audio, None);
        }
        let witness = &mut self.bottle_audio;
        renderer.sync_prop_fractures(&mut self.world, |position| {
            let played = crate::game::audio::play_bottle_shatter(audio, position);
            witness.shatter = witness.shatter.saturating_add(u64::from(played));
            crate::engine::logging::info(format_args!(
                "[quick-test bottle] prop_glass_shatter accepted={played}"
            ));
        });
        // Quick Test has no generic contact playback. Only the newly added
        // bottle cues opt into this narrow, shared route.
        self.world.drain_impact_audio(|impact, route| match route {
            ImpactAudio::BottleGlass => {
                let played = crate::game::audio::play_impact_cue(audio, "impact_glass", impact);
                witness.glass = witness.glass.saturating_add(u64::from(played));
                crate::engine::logging::info(format_args!(
                    "[quick-test bottle] impact_glass release={:?} accepted={played}",
                    impact.release
                ));
            }
            ImpactAudio::ReplacedByShatter => witness.replaced = witness.replaced.saturating_add(1),
            ImpactAudio::Surface => {}
            ImpactAudio::PistolCasing => {
                let _played = world_audio.play_pistol(
                    audio,
                    crate::game::pistol::Cue::Casing,
                    Some(impact.position),
                );
            }
        });
        for recovery in self.world.take_recoveries() {
            if recovery.outcome == crate::engine::physics::RecoveryOutcome::Suspended {
                let _hidden = renderer.set_runtime_model_visible(recovery.key, false);
            }
        }
        self.world.for_each_pose(|key, pose| {
            renderer.publish_physics_prop_pose(
                key,
                pose.position.to_array(),
                pose.rotation.to_array(),
            );
        });
        self.update_triggers(game, false);
    }

    fn sync_trigger_demand(&mut self, game: &Game) {
        let instances = self
            .authored
            .iter()
            .map(|(_, instance, _)| instance.as_str());
        self.world
            .set_capture_trigger_paths(game.entities().needs_item_trigger_paths(instances));
    }

    pub(super) fn update_triggers(&mut self, game: &mut Game, seed: bool) {
        if seed {
            self.sync_trigger_demand(game);
        }
        game.publish_item_observations(
            &mut self.world,
            &mut self.trigger_bodies,
            |key| placement_identity(&self.authored, key),
            seed,
        );
        let held = self.world.held().and_then(|key| {
            self.authored
                .iter()
                .find(|(body, _, _)| *body == key)
                .map(|(_, instance, _)| instance.clone())
        });
        game.entities_mut().observe_held_item(held);
    }
}

fn placement_identity(authored: &[(u64, String, String)], key: u64) -> Option<(&str, &str)> {
    // Prepared placements are in ascending source-index (key) order.
    let index = authored
        .binary_search_by_key(&key, |(body_key, _, _)| *body_key)
        .ok()?;
    let (_, instance, asset) = authored.get(index)?;
    Some((instance, asset))
}
