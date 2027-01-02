//! Placement claims, runtime membership and frame updates for all visible actors.
//! The same claim plan excludes fully animated models from the static prop batches.

use super::super::props::prop_instance_matrix;
use super::super::{DynamicLight, DynamicLightSet};
use super::cues::WavePlayback;
use super::{
    Character, CharacterAnimator, EntityFrame, InfluenceBounds, MAX_CHARACTERS,
    PhysicalCharacterPose, PoseCue, RagdollState, ReplicaRagdollPose, ReplicaRagdollState,
    character_bounds, tinted_albedo,
};
use crate::engine::entity::GlowCue;
use crate::engine::level::LevelSurfaces;
use crate::engine::lighting::character_cavity::CharacterCavity;
use crate::engine::props::{LoadedPropAsset, PropAssets};
use crate::engine::scene::{LocomotionSnapshot, LocomotionState, PlayerWave};
use crate::engine::spatial::Aabb;
use glam::{Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::sync::Arc;

fn next_blood_identity() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

struct PlacedCharacter {
    prop_index: usize,
    asset: Arc<LoadedPropAsset>,
    animator: CharacterAnimator,
}

struct CharacterClaimPlan {
    placements: Vec<PlacedCharacter>,
    models: Vec<String>,
}

/// Models whose every placed instance follows the character path. The same
/// plan drives native spawning and immutable caster eligibility; partial or
/// overflowing model groups keep their visible static fallback geometry.
#[must_use]
pub(in crate::engine::render::cpu) fn claimed_character_models(
    level: &crate::engine::level::LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    assets: &mut PropAssets,
) -> Vec<String> {
    character_claim_plan(level, catalog, assets).models
}

fn character_claim_plan(
    level: &crate::engine::level::LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    assets: &mut PropAssets,
) -> CharacterClaimPlan {
    let mut placements = Vec::new();
    let mut order = Vec::new();
    let mut counts: HashMap<String, (usize, usize)> = HashMap::new();
    let mut overflow_reported = false;
    for (prop_index, prop) in level.props.iter().enumerate() {
        // Water and rigid-body motion own their live transforms. Claiming the
        // authored pose here would leave a second animated copy behind.
        if prop.float.is_some() || prop.is_physics_movable() {
            continue;
        }
        let Some(model_path) = catalog.get(&prop.model).model else {
            continue;
        };
        let count = counts.entry(model_path.clone()).or_insert((0, 0));
        if count.0 == 0 {
            order.push(model_path.clone());
        }
        count.0 = count.0.saturating_add(1);
        if !placement_is_finite(prop) {
            continue;
        }
        if placements.len() >= MAX_CHARACTERS {
            if !overflow_reported {
                overflow_reported = true;
                crate::engine::logging::warn_once(
                    "character-budget",
                    format!(
                        "[characters] the level places more than {MAX_CHARACTERS} skinned \
                         characters; the rest stay in their static bind pose"
                    ),
                );
            }
            continue;
        }
        let asset = match assets.resolve_placement(&model_path, prop) {
            Ok(asset) => asset,
            Err(error) => {
                assets.report_failure(&model_path, &error);
                continue;
            }
        };
        let fitted = assets.fitted_feltling(&asset, prop.feltling_costume);
        if !asset.model.is_animatable() {
            continue;
        }
        let Some(animator) = CharacterAnimator::new_shared_appearance(
            &asset,
            &fitted.as_ref().unwrap_or(&asset).model,
        ) else {
            continue;
        };
        if prop
            .components
            .iter()
            .any(|component| matches!(component, crate::engine::level::ComponentDef::Balloon(_)))
            && animator.balloon_rig.is_none()
        {
            crate::engine::logging::warn_once(
                format!("balloon-rig:{model_path}"),
                format!(
                    "[balloons] {model_path} needs an identity-parent balloon_body and twelve named string nodes; keeping its static fallback"
                ),
            );
            continue;
        }
        placements.push(PlacedCharacter {
            prop_index,
            asset: fitted.unwrap_or(asset),
            animator,
        });
        if let Some(updated) = counts.get_mut(&model_path) {
            updated.1 = updated.1.saturating_add(1);
        }
    }
    let hidden_count = level.props.iter().filter(|prop| prop.shadow_only).count();
    let posed_hidden = placements
        .iter()
        .filter(|placement| {
            level
                .props
                .get(placement.prop_index)
                .is_some_and(|prop| prop.shadow_only)
        })
        .count();
    if hidden_count > posed_hidden {
        crate::engine::logging::warn_once(
            "shadow-only-unclaimed",
            format!(
                "[characters] {} shadow-only entities have no posed resource (unsupported/missing model or character budget); they remain hidden without a shadow",
                hidden_count.saturating_sub(posed_hidden)
            ),
        );
    }
    let models = order
        .into_iter()
        .filter(|path| {
            counts
                .get(path)
                .is_some_and(|(placed, claimed)| claimed > &0 && claimed == placed)
        })
        .collect();
    CharacterClaimPlan { placements, models }
}

/// Key prefix of one attached character light: `"glow:" + instance id`.
const GLOW_KEY_PREFIX: &str = "glow:";

/// What one [`CharacterScene::update`] pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CharacterUpdate {
    /// Characters whose pose changed and whose vertices therefore need an
    /// upload.
    pub moved: usize,
    /// Instance ids whose one-shot pose cue completed this frame, so the entity
    /// runtime can emit `animation_complete`. Empty in the common case.
    pub finished: Vec<String>,
}

/// Every character a level spawns, plus the runtime-spawned actors and the
/// model paths the static prop draw path must suppress.
#[derive(Default)]
pub struct CharacterScene {
    pub(super) pending_hands: bool,
    real_self_shadows: bool,
    pub(super) characters: Vec<Character>,
    // Reserved placements retain decoded resources, outside every live iterator.
    dormant: Vec<Character>,
    /// Runtime-spawned actors, keyed by instance id. They live in their own
    /// list so a placed character keeps its stable index whatever runtime
    /// actors come and go: the GPU side keys its entries by
    /// `Placed(index)`/`Runtime(instance id)`, never by a shared list slot.
    pub(super) runtime: Vec<Character>,
    /// Bumped on every successful runtime spawn and every despawn that removed
    /// something, and zero until the first runtime spawn. The renderer compares
    /// it against the generation its GPU side was built from, so a change is
    /// visible on the frame it happens.
    runtime_generation: u64,
    claimed_models: Vec<String>,
    /// Attached lights for this frame's glow cues, keyed by instance id.
    /// Rebuilt by [`Self::update`] after the characters advance, so every
    /// socket resolves against the pose that will draw.
    dynamic_lights: DynamicLightSet,
}

impl CharacterScene {
    /// An empty scene.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Active character self-occlusion policy, independent of world lighting.
    #[must_use]
    pub const fn real_self_shadows(&self) -> bool {
        self.real_self_shadows
    }

    /// Restores original albedo for realtime shadows, or mouth-only cavity data.
    pub fn set_real_self_shadows(&mut self, enabled: bool) {
        if self.real_self_shadows == enabled {
            return;
        }
        self.real_self_shadows = enabled;
        for character in self
            .characters
            .iter_mut()
            .chain(&mut self.runtime)
            .chain(&mut self.dormant)
        {
            if CharacterCavity::supports(&character.asset) {
                character.albedo = tinted_albedo(&character.asset, character.albedo_tint, enabled);
                character.albedo_revision = character.albedo_revision.wrapping_add(1);
            }
        }
    }

    /// Number of live characters: every placed character plus every
    /// runtime-spawned actor.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.characters.len().saturating_add(self.runtime.len())
    }

    /// True when no character is live.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.characters.is_empty() && self.runtime.is_empty()
    }

    /// The live characters, in placement order.
    ///
    /// Runtime-spawned actors are not part of this list; they are addressed by
    /// their instance id ([`Self::runtime_character`]), so a placed character's
    /// index is stable whatever runtime actors come and go.
    #[must_use]
    pub fn characters(&self) -> &[Character] {
        &self.characters
    }

    /// A placed or spawned character addressed by its stable identity.
    #[must_use]
    pub fn character(&self, instance_id: &str) -> Option<&Character> {
        self.characters
            .iter()
            .chain(self.runtime.iter())
            .find(|character| character.instance_id.as_deref() == Some(instance_id))
    }

    /// A live physical placement and its exact local skeleton, when physics owns it.
    pub(crate) fn physical_pose(&self, instance_id: &str) -> Option<PhysicalCharacterPose<'_>> {
        self.character(instance_id)?.physical_pose()
    }

    pub(crate) fn fit_feltling_bell_reach(
        &mut self,
        id: &str,
        grip: Mat4,
        item: Mat4,
        weight: f32,
    ) -> Option<f32> {
        let character = self
            .characters
            .iter_mut()
            .chain(&mut self.runtime)
            .find(|character| character.instance_id.as_deref() == Some(id))?;
        let (_, rotation, position) = character
            .transform
            .inverse()
            .mul_mat4(&item)
            .to_scale_rotation_translation();
        let target = Mat4::from_rotation_translation(rotation, position);
        character
            .animator
            .fit_feltling_bell_reach(grip, target, weight)
    }

    pub(crate) fn begin_feltling_bell_lift(&mut self, id: &str) {
        if let Some(character) = self
            .characters
            .iter_mut()
            .chain(&mut self.runtime)
            .find(|character| character.instance_id.as_deref() == Some(id))
        {
            character.animator.begin_bell_lift();
        }
    }

    /// Transfers a supported displayed skeleton to the shared articulated solver.
    ///
    /// # Errors
    /// Missing character, unsupported rig, invalid pose or exhausted physics budget.
    pub fn start_ragdoll(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
        velocity: Vec3,
    ) -> Result<(), String> {
        let character = self
            .characters
            .iter_mut()
            .chain(self.runtime.iter_mut())
            .find(|character| character.instance_id() == Some(id))
            .ok_or("ragdoll character does not exist")?;
        let skin = character
            .asset
            .model
            .skin
            .as_ref()
            .ok_or("ragdoll requires a skinned model")?;
        let previous = if character.pose_history.len() == character.animator.node_globals.len() {
            &character.pose_history
        } else {
            &character.animator.node_globals
        };
        world.start_character_ragdoll(
            id,
            &crate::engine::physics::ragdoll::RagdollInput {
                skin,
                globals: &character.animator.node_globals,
                previous,
                placement: character.transform,
                previous_placement: character.previous_transform,
                delta: character.pose_delta,
            },
            &character.asset,
            velocity,
        )?;
        character.ragdoll = RagdollState::Physical(InfluenceBounds::new(
            &character.asset.model,
            character.animator.deltas.len(),
        ));
        let _cleared = character.animator.clear_zombie_motion();
        character.animator.cue_finished = false;
        Ok(())
    }

    /// A rigid proxy already contains the contact impulse. Inherit that velocity
    /// exactly once rather than adding the renderer's previous-frame displacement.
    /// # Errors
    /// Rejects missing actors, invalid assets or exhausted runtime budgets.
    pub fn start_ragdoll_from_body(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
        velocity: Vec3,
    ) -> Result<(), String> {
        let actor = self
            .runtime_character_mut(id)
            .ok_or("Runtime character missing")?;
        actor.previous_transform = actor.transform;
        actor.pose_delta = 0.0;
        actor.pose_history.clone_from(&actor.animator.node_globals);
        self.start_ragdoll(id, world, velocity)
    }

    /// Rolls back an uncommitted handoff without changing the displayed animation.
    pub fn cancel_ragdoll(&mut self, id: &str, world: &mut crate::engine::physics::ItemWorld) {
        let _removed = world.remove_ragdoll(id);
        if let Some(character) = self
            .characters
            .iter_mut()
            .chain(self.runtime.iter_mut())
            .find(|character| character.instance_id() == Some(id))
        {
            character.ragdoll = RagdollState::for_asset(&character.asset);
        }
    }

    /// Restores the authored placement and a fresh animation clock, without stand-up.
    pub fn reset_ragdoll(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
    ) -> bool {
        let Some(character) = self
            .characters
            .iter_mut()
            .chain(self.runtime.iter_mut())
            .find(|character| character.instance_id() == Some(id))
        else {
            return false;
        };
        if !character.ragdoll.is_physical() {
            return false;
        }
        let Some(animator) = CharacterAnimator::new_shared(&character.asset) else {
            return false;
        };
        let _removed = world.remove_ragdoll(id);
        let previous_revision = character.animator.revision;
        character.animator = animator;
        // A new animator must invalidate the resident GPU revision even if its
        // initial counter happens to equal the final physics counter.
        character.animator.revision = previous_revision.wrapping_add(1);
        character.transform = character.authored_transform;
        character.ragdoll = RagdollState::Animated;
        character.pose_history.clear();
        character.pose_delta = 0.0;
        character.world_bounds = character_bounds(character.bind_bounds, &character.transform);
        true
    }

    /// Publishes physics through the existing skinning, normals, bounds and light path.
    pub fn sync_ragdolls(&mut self, world: &crate::engine::physics::ItemWorld) {
        for character in self
            .characters
            .iter_mut()
            .chain(self.runtime.iter_mut())
            .filter(|character| character.ragdoll.is_physical())
        {
            let Some(id) = character.instance_id.as_deref() else {
                continue;
            };
            if world.write_ragdoll_pose(id, &mut character.animator.node_globals) {
                character.animator.compute_deltas();
                character.animator.revision = character.animator.revision.wrapping_add(1);
                let RagdollState::Physical(influences) = &character.ragdoll else {
                    continue;
                };
                let bounds = influences.posed(&character.animator, character.transform);
                character.world_bounds = bounds;
            }
        }
    }

    /// Rebuild placed GPU membership by birth identity on the next sync.
    pub(crate) fn set_actor_membership(&mut self, id: &str, active: bool) -> bool {
        let matches = |actor: &Character| actor.instance_id() == Some(id);
        let live = self.characters.iter().position(matches);
        if active {
            let actor = if let Some(index) = live {
                self.characters.get_mut(index)
            } else if let Some(index) = self.dormant.iter().position(matches) {
                let placement = self.dormant.remove(index);
                let slot = self
                    .characters
                    .partition_point(|other| other.prop_index < placement.prop_index);
                self.characters.insert(slot, placement);
                self.characters.get_mut(slot)
            } else {
                None
            };
            let Some(character) = actor else {
                return false;
            };
            let Some(animator) = CharacterAnimator::new_shared(&character.asset) else {
                return false;
            };
            character.animator = animator;
            character.blood_identity = next_blood_identity();
            character.transform = character.authored_transform;
            character.previous_transform = character.transform;
            character.ragdoll = RagdollState::for_asset(&character.asset);
            character.pose_history.clear();
            character.pose_delta = 0.0;
            character.world_bounds = character_bounds(character.bind_bounds, &character.transform);
            character.opacity = 1.0;
            character.runtime_visible = true;
        } else {
            let Some(index) = live else {
                return self.dormant.iter().any(matches);
            };
            self.dormant.push(self.characters.remove(index));
        }
        let _removed = self
            .dynamic_lights
            .remove(&format!("{GLOW_KEY_PREFIX}{id}"));
        self.runtime_generation = self.runtime_generation.wrapping_add(1);
        true
    }

    /// Hides/restores a placed or spawned character and all of its passes.
    pub fn set_character_visible(&mut self, instance_id: &str, visible: bool) -> bool {
        let Some(character) = self
            .characters
            .iter_mut()
            .chain(self.runtime.iter_mut())
            .find(|character| character.instance_id.as_deref() == Some(instance_id))
        else {
            return false;
        };
        character.runtime_visible = visible;
        if !visible {
            let _removed = self
                .dynamic_lights
                .remove(&format!("{GLOW_KEY_PREFIX}{instance_id}"));
        }
        true
    }

    /// The number of runtime-spawned characters currently live.
    #[must_use]
    pub const fn runtime_len(&self) -> usize {
        self.runtime.len()
    }

    /// Monotonic counter bumped on every runtime spawn/despawn.
    #[must_use]
    pub const fn runtime_generation(&self) -> u64 {
        self.runtime_generation
    }

    /// The live runtime character with this instance id, if any.
    #[must_use]
    pub fn runtime_character(&self, instance_id: &str) -> Option<&Character> {
        self.runtime
            .iter()
            .find(|character| character.instance_id.as_deref() == Some(instance_id))
    }

    /// The live runtime character with this instance id, if any (mutable).
    pub fn runtime_character_mut(&mut self, instance_id: &str) -> Option<&mut Character> {
        self.runtime
            .iter_mut()
            .find(|character| character.instance_id.as_deref() == Some(instance_id))
    }

    /// The live runtime-spawned characters, in spawn order.
    ///
    /// This is the enumeration the GPU side walks when it builds its keyed
    /// entries; placed characters keep [`Self::characters`] and their stable
    /// indices.
    #[must_use]
    pub(crate) fn runtime_characters(&self) -> &[Character] {
        &self.runtime
    }

    /// Every placement of this model path is a character, so the static prop
    /// draw path must not draw its bind-pose batch on top of the animation.
    ///
    /// A model with even one unclaimed placement (the character cap was
    /// reached) stays in the static path; suppressing its batch would also
    /// remove that placement's geometry.
    #[must_use]
    pub fn claimed_models(&self) -> &[String] {
        &self.claimed_models
    }

    /// Keeps live pose and cue playback across graphics rebuilds. Identity is per
    /// placement; a changed model keeps its new animator instead of applying
    /// incompatible rig state from the previous asset.
    pub fn inherit_playback_from(&mut self, previous: &mut Self) {
        // Runtime actors have no authored placement to recreate.
        self.runtime = std::mem::take(&mut previous.runtime);
        self.runtime_generation = previous.runtime_generation;
        for id in previous
            .characters
            .iter()
            .filter_map(Character::instance_id)
        {
            if self
                .dormant
                .iter()
                .any(|actor| actor.instance_id() == Some(id))
            {
                let _restored = self.set_actor_membership(id, true);
            }
        }
        for dormant in &previous.dormant {
            if let Some(id) = dormant.instance_id() {
                let _withdrawn = self.set_actor_membership(id, false);
            }
        }
        // Transported actors need not be dependencies of the destination
        // member. After eviction their freshly decoded allocation can differ.
        // Compare the complete model (including skin and supplemented clips)
        // just once per live pair, never by name, vertex count or rig alone.
        let mut equivalent = HashMap::new();
        for character in &mut self.characters {
            let Some(id) = character.instance_id.as_deref() else {
                continue;
            };
            let Some(old) = previous.characters.iter_mut().find(|old| {
                if old.instance_id.as_deref() != Some(id)
                    || old.asset.model_path != character.asset.model_path
                {
                    return false;
                }
                Arc::ptr_eq(&old.asset, &character.asset)
                    || *equivalent
                        .entry((Arc::as_ptr(&old.asset), Arc::as_ptr(&character.asset)))
                        .or_insert_with(|| old.asset.model == character.asset.model)
            }) else {
                continue;
            };
            character.blood_identity = old.blood_identity;
            std::mem::swap(&mut character.animator, &mut old.animator);
            character.transform = old.transform;
            character.world_bounds = old.world_bounds;
            std::mem::swap(&mut character.ragdoll, &mut old.ragdoll);
            character.authored_transform = old.authored_transform;
            std::mem::swap(&mut character.pose_history, &mut old.pose_history);
            character.pose_delta = old.pose_delta;
            character.previous_transform = old.previous_transform;
            character.opacity = old.opacity;
            character.runtime_visible = old.runtime_visible;
        }
    }

    /// Claims every placed prop whose resolved model carries a skin.
    ///
    /// Placement uses the same transform as the static path, so a character
    /// stands exactly where its prop entry says.
    /// A model whose asset fails to resolve is left to the
    /// static path's placeholder handling.
    #[must_use]
    pub fn spawn_characters(
        level: &crate::engine::level::LevelDef,
        catalog: &crate::engine::loader::PropCatalog,
        assets: &mut PropAssets,
    ) -> Self {
        let surfaces = LevelSurfaces::new(level);
        let instance_ids = level.prop_instance_ids();
        let mut characters: Vec<Character> = Vec::new();
        let plan = character_claim_plan(level, catalog, assets);
        for placement in plan.placements {
            let PlacedCharacter {
                prop_index,
                asset,
                animator,
            } = placement;
            let Some(prop) = level.props.get(prop_index) else {
                continue;
            };
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
            let transform = prop_instance_matrix(prop, base_y);
            let tint = catalog.tint(&prop.model).unwrap_or([1.0; 3]);
            let albedo = tinted_albedo(&asset, tint, false);
            let texture = prop.character_texture.as_deref().and_then(|id| {
                match assets.character_texture(catalog.assets(), id) {
                    Ok(image) => Some(image),
                    Err(error) => {
                        crate::engine::logging::warn(format_args!("[characters] {error}"));
                        None
                    }
                }
            });
            let bind_bounds = asset_bounds(&asset);
            let world_bounds = character_bounds(bind_bounds, &transform);
            let instance_id = instance_ids
                .get(prop_index)
                .map(|id| id.trim())
                .filter(|id| !id.is_empty())
                .map(str::to_string);
            characters.push(Character {
                prop_index: Some(prop_index),
                blood_identity: next_blood_identity(),
                ragdoll: RagdollState::for_asset(&asset),
                asset,
                texture,
                transform,
                animator,
                albedo,
                albedo_revision: 0,
                albedo_tint: tint,
                bind_bounds,
                balloon_color: None,

                authored_transform: transform,
                pose_history: Vec::new(),
                pose_delta: 0.0,
                previous_transform: transform,
                world_bounds,
                instance_id,
                scale: prop.scale,
                pose_tilt: Quat::from_euler(
                    glam::EulerRot::YXZ,
                    0.0,
                    prop.pitch_degrees.to_radians(),
                    prop.roll_degrees.to_radians(),
                ),
                opacity: 1.0,
                runtime_locomotion: None,
                runtime_one_shot: None,
                runtime_frame_delta: None,
                runtime_glow: None,
                runtime_visible: true,
                shadow_only: prop.shadow_only,
                occludes: prop.occludes,
            });
        }
        let mut dormant = Vec::new();
        for index in (0..characters.len()).rev() {
            if characters
                .get(index)
                .and_then(|actor| actor.prop_index)
                .and_then(|i| level.props.get(i))
                .is_some_and(|prop| !prop.starts_active())
            {
                dormant.push(characters.remove(index));
            }
        }
        let claimed_models = plan.models;
        Self {
            pending_hands: false,
            real_self_shadows: false,
            characters,
            dormant,
            runtime: Vec::new(),
            runtime_generation: 0,
            claimed_models,
            dynamic_lights: DynamicLightSet::new(),
        }
    }

    /// Spawns one runtime character from a catalogue model id.
    ///
    /// Resolves the model through `catalog`/`assets` exactly like
    /// [`Self::spawn_characters`], accepting either a catalogue
    /// registry id or a raw model path, and requires an animatable model
    /// (`PropModel::is_animatable` plus [`CharacterAnimator::new`]). Refuses when
    /// the model cannot resolve, is not animatable, the position or scale are
    /// not finite/positive, or the placed + runtime character budget
    /// ([`MAX_CHARACTERS`]) is full. A live runtime character with the same
    /// instance id is replaced in place, which is a change like any other.
    ///
    /// # Errors
    ///
    /// Returns the reason the spawn was refused. A refused spawn leaves the
    /// scene untouched.
    #[expect(
        clippy::too_many_arguments,
        reason = "one spawn operation resolves and places a model against the installed scene"
    )]
    pub fn spawn_runtime_character(
        &mut self,
        level: &crate::engine::level::LevelDef,
        catalog: &crate::engine::loader::PropCatalog,
        assets: &mut PropAssets,
        instance_id: &str,
        model: &str,
        position: Vec3,
        yaw_degrees: f32,
        scale: f32,
    ) -> Result<(), String> {
        let trimmed_id = instance_id.trim();
        if trimmed_id.is_empty() {
            return Err("a runtime character needs a non-empty instance id".to_string());
        }
        if !position.is_finite() || !yaw_degrees.is_finite() || !scale.is_finite() || scale <= 0.0 {
            return Err(format!(
                "the runtime character `{trimmed_id}` has a non-finite position or yaw, \
                 or a non-positive scale"
            ));
        }
        let replaced = self
            .runtime
            .iter()
            .position(|character| character.instance_id.as_deref() == Some(trimmed_id));
        if replaced.is_none() && self.len().saturating_add(self.dormant.len()) >= MAX_CHARACTERS {
            return Err(format!(
                "the character budget ({MAX_CHARACTERS}) is full; the runtime character \
                 `{trimmed_id}` was not spawned"
            ));
        }
        // The catalogue maps a registry id to its model path; a string the
        // catalogue does not know is tried as a model path directly, exactly
        // like the dynamic runtime spawn and the placed character path.
        let entry = catalog.get(model);
        let path = entry
            .model
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| model.to_string());
        let asset = match assets.resolve(&path) {
            Ok(asset) => asset,
            Err(error) => {
                assets.report_failure(&path, &error);
                return Err(format!(
                    "the runtime model `{path}` did not resolve: {error}"
                ));
            }
        };
        if !asset.model.is_animatable() {
            return Err(format!(
                "the runtime model `{path}` carries no skin or animation; it cannot be posed"
            ));
        }
        let Some(animator) = CharacterAnimator::new_shared(&asset) else {
            return Err(format!("the runtime model `{path}` has no poseable rig"));
        };
        let base_y = LevelSurfaces::new(level)
            .floor_y_at(position.x, position.z)
            .unwrap_or(0.0);
        let transform = runtime_instance_matrix(position, base_y, yaw_degrees, scale);
        let tint = catalog.tint(model).unwrap_or([1.0; 3]);
        let bind_bounds = asset_bounds(&asset);
        let world_bounds = character_bounds(bind_bounds, &transform);
        let character = Character {
            prop_index: None,
            blood_identity: next_blood_identity(),
            albedo: tinted_albedo(&asset, tint, self.real_self_shadows),
            ragdoll: RagdollState::for_asset(&asset),
            asset,
            texture: None,
            transform,
            animator,
            albedo_revision: 0,
            albedo_tint: tint,
            bind_bounds,
            balloon_color: None,

            authored_transform: transform,
            pose_history: Vec::new(),
            pose_delta: 0.0,
            previous_transform: transform,
            world_bounds,
            instance_id: Some(trimmed_id.to_string()),
            scale,
            pose_tilt: Quat::IDENTITY,
            opacity: 1.0,
            runtime_locomotion: None,
            runtime_one_shot: None,
            runtime_frame_delta: None,
            runtime_glow: None,
            runtime_visible: true,
            shadow_only: false,
            occludes: true,
        };
        match replaced {
            Some(index) => {
                if let Some(slot) = self.runtime.get_mut(index) {
                    *slot = character;
                }
            }
            None => self.runtime.push(character),
        }
        self.runtime_generation = self.runtime_generation.wrapping_add(1);
        Ok(())
    }

    /// Changes per-instance linear albedo, preserving the shared PNG and rig.
    pub fn set_runtime_character_tint(&mut self, id: &str, tint: [f32; 3]) -> bool {
        if !tint
            .into_iter()
            .all(|value| value.is_finite() && (0.0..=1.0).contains(&value))
        {
            return false;
        }
        let real_self_shadows = self.real_self_shadows;
        let Some(actor) = self.runtime_character_mut(id) else {
            return false;
        };
        if actor.albedo_tint.map(f32::to_bits) != tint.map(f32::to_bits) {
            actor.albedo_tint = tint;
            actor.albedo = tinted_albedo(&actor.asset, tint, real_self_shadows);
            actor.albedo_revision = actor.albedo_revision.wrapping_add(1);
            actor.animator.revision = actor.animator.revision.wrapping_add(1);
        }
        true
    }

    /// Selects an albedo binding while retaining the actor's independent pose.
    pub fn set_runtime_character_texture(
        &mut self,
        id: &str,
        texture: Option<Arc<crate::engine::loader::RawImage>>,
    ) -> bool {
        let Some(actor) = self.runtime_character_mut(id) else {
            return false;
        };
        let unchanged = match (&actor.texture, &texture) {
            (Some(current), Some(requested)) => Arc::ptr_eq(current, requested),
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            return true;
        }
        actor.texture = texture;
        // A replacement sheet can change MASK and BLEND coverage without a pose change.
        actor.albedo_revision = actor.albedo_revision.wrapping_add(1);
        self.runtime_generation = self.runtime_generation.wrapping_add(1);
        true
    }

    /// Removes a runtime character; true when one was removed.
    pub fn despawn_runtime_character(&mut self, instance_id: &str) -> bool {
        let Some(index) = self
            .runtime
            .iter()
            .position(|character| character.instance_id.as_deref() == Some(instance_id))
        else {
            return false;
        };
        drop(self.runtime.remove(index));
        let _removed_light = self
            .dynamic_lights
            .remove(&format!("{GLOW_KEY_PREFIX}{instance_id}"));
        self.runtime_generation = self.runtime_generation.wrapping_add(1);
        true
    }

    /// Sets a live runtime character's placement (position + yaw in degrees);
    /// true when one exists. The animator keeps playing.
    ///
    /// A non-finite position or yaw is refused without moving the character, so
    /// a malformed frame cannot poison its culling bounds.
    pub fn set_runtime_character_transform(
        &mut self,
        instance_id: &str,
        position: Vec3,
        yaw_degrees: f32,
    ) -> bool {
        if !position.is_finite() || !yaw_degrees.is_finite() {
            return false;
        }
        let Some(character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        character.set_pose(position, yaw_degrees.to_radians());
        true
    }

    /// Sets a runtime actor's complete world pose, retaining its local rig.
    /// Rotations are normalized after rejecting zero/non-finite inputs.
    pub fn set_runtime_character_pose(
        &mut self,
        instance_id: &str,
        position: Vec3,
        orientation: Quat,
    ) -> bool {
        if !position.is_finite()
            || !orientation.is_finite()
            || orientation.length_squared() <= f32::EPSILON
            || !orientation.length_squared().is_finite()
        {
            return false;
        }
        let Some(character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        character.set_oriented_pose(position, orientation.normalize());
        true
    }

    /// Supplies the retained movement state for a runtime actor's own rig.
    pub fn set_runtime_character_locomotion(
        &mut self,
        instance_id: &str,
        locomotion: LocomotionSnapshot,
    ) -> bool {
        let Some(character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        character.runtime_locomotion = Some(locomotion);
        true
    }

    /// Only player mannequins opt into the right-arm gesture. An ordinary
    /// one-shot of the same source clip still plays the whole authored pose.
    pub(crate) fn set_player_wave(&mut self, instance_id: &str, request: PlayerWave) -> bool {
        let Some(character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        let animator = &mut character.animator;
        match request {
            PlayerWave::Start => {
                if character.ragdoll.is_physical() || animator.is_rigid() {
                    return false;
                }
                let Some(wave) = WavePlayback::start(animator) else {
                    return false;
                };
                animator.player_wave = Some(Box::new(wave));
            }
            PlayerWave::Cancel => {
                if let Some(wave) = &mut animator.player_wave {
                    // Restore locomotion on the next pose pass, even when paused.
                    wave.time = None;
                }
            }
            PlayerWave::Background(elapsed) => {
                if let Some(wave) = &mut animator.player_wave {
                    wave.background_step = elapsed.as_secs_f32();
                }
            }
        }
        true
    }

    /// Starts or restarts an authored runtime one-shot. `None` lets the next
    /// pose pass use locomotion. Entity frame cues retain priority.
    pub fn set_runtime_character_one_shot(
        &mut self,
        instance_id: &str,
        clip: Option<&str>,
    ) -> bool {
        let Some(character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        character.runtime_one_shot = if let Some(name) = clip {
            if character.ragdoll.is_physical()
                || !character
                    .animator
                    .clip_duration(name)
                    .is_some_and(|duration| duration.is_finite() && duration > 0.0)
            {
                return false;
            }
            if character.animator.active_clip_time(name).is_some() {
                character.animator.restart_cue();
            }
            Some(PoseCue::Clip {
                name: name.into(),
                once: true,
                paused: false,
            })
        } else {
            None
        };
        true
    }

    /// Overrides time for the next animation pass, then returns to world time.
    pub fn set_runtime_character_frame_delta(
        &mut self,
        instance_id: &str,
        delta_seconds: f32,
    ) -> bool {
        if !delta_seconds.is_finite() || delta_seconds < 0.0 {
            return false;
        }
        let Some(character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        character.runtime_frame_delta = Some(delta_seconds);
        true
    }

    /// Retains a runtime visual's attached glow, reserving its bounded slot.
    /// Invalid cues or a full light budget leave the previous glow unchanged.
    pub fn set_runtime_character_glow(&mut self, instance_id: &str, glow: Option<GlowCue>) -> bool {
        let Some(character) = self.runtime_character(instance_id) else {
            return false;
        };
        let key = format!("{GLOW_KEY_PREFIX}{instance_id}");
        if let Some(cue) = glow.as_ref() {
            if !runtime_glow_is_valid(cue) {
                return false;
            }
            let Some(light) = attached_character_light(character, key.clone(), cue) else {
                return false;
            };
            if light.intensity > 0.0 {
                if !self.dynamic_lights.insert(light) {
                    return false;
                }
            } else {
                let _removed_light = self.dynamic_lights.remove(&key);
            }
        } else {
            let _removed_light = self.dynamic_lights.remove(&key);
        }
        let Some(live_character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        live_character.runtime_glow = glow;
        true
    }

    /// Hides a retained runtime actor and its attached light without respawning.
    pub fn set_runtime_character_visible(&mut self, instance_id: &str, visible: bool) -> bool {
        let Some(character) = self.runtime_character_mut(instance_id) else {
            return false;
        };
        character.runtime_visible = visible;
        if !visible {
            let _removed_light = self
                .dynamic_lights
                .remove(&format!("{GLOW_KEY_PREFIX}{instance_id}"));
        }
        true
    }

    /// Advances every character's pose by `delta_seconds`.
    ///
    /// Each actor follows its own explicit pose cue, supplied locomotion or
    /// actual frame displacement. A stationary skinned actor advances its idle
    /// animation; an unaddressed rigid prop retains its current pose.
    pub fn update(&mut self, delta_seconds: f32, frames: &[EntityFrame]) -> CharacterUpdate {
        let mut moved = 0usize;
        let mut finished: Vec<String> = Vec::new();
        for character in self.characters.iter_mut().chain(&mut self.runtime) {
            let frame = character
                .instance_id()
                .and_then(|id| frames.iter().find(|frame| frame.instance_id == id));
            let step = character.runtime_frame_delta.unwrap_or(delta_seconds);
            let changed = Self::advance_character(character, delta_seconds, frame);
            if character.prepare_hands(step, changed, &mut self.pending_hands) || changed {
                moved = moved.saturating_add(1);
            }
            if character.animator.take_cue_finished()
                && let Some(instance_id) = character.instance_id.clone()
            {
                finished.push(instance_id);
            }
            // The socket resolves against the pose this frame will draw.
            Self::update_dynamic_light(&mut self.dynamic_lights, character, frame);
        }
        CharacterUpdate { moved, finished }
    }

    /// Applies a character's attached light from the same handoff as its pose.
    ///
    /// One light per character whose frame carries a glow and whose effective
    /// intensity (`glow.intensity`, scaled by the clamped instance opacity when
    /// the cue asked for a fade) is positive and finite. The position is the
    /// world position of the glow's socket — `character.transform() *
    /// animator.node_global(socket)` in model space — or, when no socket is
    /// authored or the node does not resolve, the placement applied to the
    /// entity-local offset. Runtime visuals may retain a cue without a frame.
    /// An absent cue or zero effective intensity removes the key.
    fn update_dynamic_light(
        lights: &mut DynamicLightSet,
        character: &Character,
        frame: Option<&EntityFrame>,
    ) {
        let Some(instance_id) = character.instance_id() else {
            return;
        };
        let glow = frame
            .and_then(|handoff| handoff.glow.as_ref())
            .or(character.runtime_glow.as_ref());
        // Ordinary balloons carry no glow. Do not allocate a light key
        // for a character that has never had an attached light.
        if glow.is_none()
            && !lights
                .lights()
                .iter()
                .any(|light| light.key.strip_prefix(GLOW_KEY_PREFIX) == Some(instance_id))
        {
            return;
        }
        let mut key =
            String::with_capacity(GLOW_KEY_PREFIX.len().saturating_add(instance_id.len()));
        key.push_str(GLOW_KEY_PREFIX);
        key.push_str(instance_id);
        let Some(glow_cue) = glow else {
            let _removed_value = lights.remove(&key);
            return;
        };
        let Some(light) = attached_character_light(character, key.clone(), glow_cue) else {
            let _removed_value_2 = lights.remove(&key);
            return;
        };
        if light.intensity <= 0.0 {
            let _removed_light = lights.remove(&key);
            return;
        }
        if !lights.insert(light) {
            // A malformed cue must not leave the previous light active.
            let _removed_value_3 = lights.remove(&key);
        }
    }

    /// The attached lights this frame's glow cues produced.
    ///
    /// The lighting subsystem resolves these alongside the authored sources.
    #[must_use]
    pub const fn dynamic_lights(&self) -> &DynamicLightSet {
        &self.dynamic_lights
    }

    /// Bounded read-only pose evidence for explicit native trace events.
    /// Normal rendering never calls this allocating diagnostic path.
    #[must_use]
    pub fn animation_diagnostics(&self, frames: &[EntityFrame]) -> serde_json::Value {
        let characters: Vec<_> = self
            .characters
            .iter()
            .chain(self.runtime.iter())
            .map(|character| {
                let animator = &character.animator;
                let name_of = |index| {
                    animator
                        .named
                        .iter()
                        .find(|(_, candidate)| *candidate == index)
                        .map(|(name, _)| name.as_str())
                };
                let cue = animator.cue.as_ref().map(|cue| {
                    let duration = animator
                        .clips
                        .as_ref()
                        .and_then(|player| player.clips.get(cue.clip))
                        .map(|clip| clip.duration);
                    serde_json::json!({"clip":name_of(cue.clip), "time":cue.time,
                        "duration":duration, "once":cue.once, "paused":cue.paused,
                        "finished":cue.finished})
                });
                let instance_id = character.instance_id();
                let glow_cue = instance_id
                    .and_then(|target_id| frames.iter().find(|frame| frame.instance_id == target_id))
                    .and_then(|frame| frame.glow.as_ref())
                    .or(character.runtime_glow.as_ref());
                let socket = glow_cue.and_then(|socket_glow| socket_glow.socket.as_deref());
                let socket_global = socket.and_then(|name| animator.node_global(name));
                let socket_world = socket_global.map(|global| {
                    character
                        .transform
                        .transform_point3(global.transform_point3(Vec3::ZERO))
                        .to_array()
                });
                let sockets:std::collections::BTreeMap<_,_>=["acoustic_origin","foot_front","foot_left","foot_right","head","hand_L","hand_R"].into_iter().filter_map(|name| {
                    let local=animator.node_global(name)?;
                    let world=character.transform.mul_mat4(&local);
                    Some((name,serde_json::json!({"position":world.transform_point3(Vec3::ZERO),"local_y_axis":world.transform_vector3(Vec3::Y).normalize_or_zero()})))
                }).collect();
                let installed_light = instance_id.and_then(|light_id| {
                    self.dynamic_lights
                        .get(&format!("{GLOW_KEY_PREFIX}{light_id}"))
                });
                // Explicit native trace only: inspect every posed vertex so
                // acceptance can audit full-body containment, not a root point.
                let posed = character.bounds_for_skin(animator.draw_deltas());
                serde_json::json!({"id":instance_id, "cue":cue, "revision":animator.revision,"pose_sockets":sockets,"native_pose_globals":(std::env::var_os("PLACES_BENCH").is_some() && std::env::var_os("PLACES_TALL_GUEST_DUMP_POSE").is_some()).then(||animator.named_globals().into_iter().map(|(name,matrix)|(name,character.transform.mul_mat4(&matrix))).collect::<Vec<_>>()),
                    "posed_bounds":{"min":posed.min,"max":posed.max},
                    "ragdoll_owned":character.ragdoll.is_physical(),
                    "mesh_visible":character.is_visible(), "shadow_only":character.shadow_only(),
                    "flashlight_caster":character.casts_flashlight_shadow(), "opacity":character.opacity(),
                    "automatic_clip":animator.clips.as_ref().and_then(|player| name_of(player.active)),
                    "origin":character.transform.transform_point3(Vec3::ZERO).to_array(),
                    "root_world_position":animator.node_global("root").map(|root| {
                        character.transform.transform_point3(root.transform_point3(Vec3::ZERO)).to_array()
                    }),
                    "socket":socket, "socket_resolved":socket_global.is_some(),
                    "socket_world_position":socket_world,
                    "light_position":installed_light.map(|attachment| attachment.position.to_array())})
            })
            .collect();
        characters.into()
    }

    fn apply_frame_transform(character: &mut Character, frame: &EntityFrame) {
        if let Some((position, rotation)) = frame.rigid_transform {
            if position.is_finite()
                && rotation.is_finite()
                && (rotation.length_squared() - 1.0).abs() <= 0.001
            {
                let transform = Mat4::from_scale_rotation_translation(
                    Vec3::splat(character.scale),
                    rotation,
                    position,
                );
                if character.transform != transform {
                    character.set_oriented_pose(position, rotation);
                }
            }
            return;
        }
        if let Some((position, yaw)) = frame.transform
            && (matches!(
                frame.cue,
                Some(PoseCue::Articulated {
                    name: _,
                    progress: _,
                    joints: _
                })
            ) || !transforms_agree(
                character.transform,
                position,
                character.scale,
                yaw,
                character.pose_tilt,
            ))
        {
            character.set_pose(position, yaw);
        }
    }

    fn apply_conversation_gaze(character: &mut Character, world_target: Option<Vec3>) -> bool {
        let target =
            world_target.map(|world| character.transform.inverse().transform_point3(world));
        let needs_restore = character.animator.last_head_target.is_some();
        if target.is_none() && !needs_restore {
            return false;
        }
        let applied = target.filter(|local| character.animator.apply_head_gaze(*local));
        character.animator.last_head_target = applied;
        if needs_restore && applied.is_none() {
            character.animator.compose_globals();
            character.animator.compute_deltas();
            character.animator.revision = character.animator.revision.wrapping_add(1);
        }
        applied.is_some() || needs_restore
    }

    /// Advances one character against this frame's handoff.
    ///
    /// Animation ownership stays with the actor, including an absent frame.
    fn advance_character(
        character: &mut Character,
        delta_seconds: f32,
        frame: Option<&EntityFrame>,
    ) -> bool {
        let previous_ragdoll = character.animator.replica_ragdoll.take();
        if matches!(character.ragdoll, RagdollState::Animated) && delta_seconds > 0.0 {
            character
                .pose_history
                .clone_from(&character.animator.node_globals);
            character.pose_delta = delta_seconds;
            character.previous_transform = character.transform;
        }
        let animation_delta = character
            .runtime_frame_delta
            .take()
            .unwrap_or(delta_seconds);
        let replica_pose = frame.and_then(ReplicaRagdollPose::from_frame);
        let handed_back = replica_pose.is_none()
            && !character.ragdoll.is_physical()
            && previous_ragdoll.is_some();
        if let Some(previous) = previous_ragdoll.as_ref().filter(|_| handed_back) {
            Self::release_replica_ragdoll(character, previous);
        }
        let previous_position = character.transform.w_axis.truncate();
        if let Some(entity_frame) = frame {
            let replica = replica_pose.map(|pose| {
                let original = ReplicaRagdollState {
                    original_transform: character.transform,
                    original_opacity: character.opacity,
                    original_shadow_only: character.shadow_only,
                    pose,
                    revision: None,
                };
                (pose, previous_ragdoll.unwrap_or(original))
            });
            // Visibility/coverage never chooses the animation driver.
            character.set_opacity(entity_frame.opacity);
            character.shadow_only = entity_frame.shadow_only;
            if character.ragdoll.is_physical() {
                return false;
            }
            let previous_transform = character.transform;
            Self::apply_frame_transform(character, entity_frame);
            let rigid_moved =
                entity_frame.rigid_transform.is_some() && character.transform != previous_transform;
            if let Some(balloon) = entity_frame.balloon {
                return character.set_balloon_pose(balloon);
            }
            if let Some(cue) = entity_frame.cue.as_ref() {
                let changed = Self::advance_frame_pose(
                    character,
                    entity_frame,
                    cue,
                    animation_delta,
                    replica,
                    rigid_moved,
                );
                return changed || handed_back;
            }
        }
        if character.ragdoll.is_physical() {
            return false;
        }
        let cleared = character.animator.clear_zombie_motion();
        if let Some(cue) = character.runtime_one_shot.as_ref() {
            let changed = character.animator.update_cued(animation_delta, cue);
            if character.animator.take_cue_finished() {
                character.runtime_one_shot = None;
            }
            return changed || cleared || handed_back;
        }
        let changed = if let Some(locomotion) = character.runtime_locomotion {
            if character.animator.is_rigid() {
                character
                    .animator
                    .update_cued(animation_delta, &PoseCue::Idle)
            } else {
                character.animator.update(animation_delta, locomotion)
            }
        } else if character.animator.is_rigid() {
            false
        } else {
            let current_position = character.transform.w_axis.truncate();
            let displacement = Vec3::new(
                current_position.x - previous_position.x,
                current_position.y - previous_position.y,
                current_position.z - previous_position.z,
            );
            character.animator.update(
                animation_delta,
                actor_locomotion(displacement, animation_delta),
            )
        };
        changed || cleared || handed_back
    }

    fn release_replica_ragdoll(character: &mut Character, previous: &ReplicaRagdollState) {
        character.transform = previous.original_transform;
        character.set_opacity(previous.original_opacity);
        character.shadow_only = previous.original_shadow_only;
        character.animator.restore_bind_pose();
        character.world_bounds = character_bounds(character.bind_bounds, &character.transform);
    }

    fn advance_frame_pose(
        character: &mut Character,
        entity_frame: &EntityFrame,
        cue: &PoseCue,
        animation_delta: f32,
        replica: Option<(ReplicaRagdollPose, ReplicaRagdollState)>,
        rigid_moved: bool,
    ) -> bool {
        let replica_pose = replica.as_ref().map(|(pose, _)| *pose);
        let repeated = replica.as_ref().is_some_and(|(pose, previous)| {
            previous.pose == *pose && previous.revision == Some(character.animator.revision)
        });
        let base_changed = match replica_pose {
            Some(ReplicaRagdollPose::Bind) if !repeated => {
                character.animator.restore_bind_pose();
                true
            }
            Some(ReplicaRagdollPose::Bind) => false,
            Some(ReplicaRagdollPose::Joints)
                if repeated
                    && character
                        .animator
                        .matches_articulated_cue(Some(cue), "ragdoll", 0.0) =>
            {
                false
            }
            Some(ReplicaRagdollPose::Joints | ReplicaRagdollPose::Sample) | None => {
                character.animator.update_cued(animation_delta, cue)
            }
        };
        let posed = Self::apply_conversation_gaze(character, entity_frame.head_target);
        let drawn = character
            .animator
            .set_zombie_motion(cue, base_changed || posed);
        let changed = base_changed || posed || drawn;
        character.animator.replica_ragdoll = replica.map(|(pose, mut state)| {
            state.pose = pose;
            state.revision = Some(character.animator.revision);
            state
        });
        if (changed || rigid_moved)
            && (replica_pose == Some(ReplicaRagdollPose::Bind)
                || matches!(
                    cue,
                    PoseCue::Sample {
                        name: _,
                        progress: _
                    } | PoseCue::Articulated {
                        name: _,
                        progress: _,
                        joints: _
                    } | PoseCue::SampleBlend {
                        name: _,
                        progress: _,
                        from: _,
                        from_progress: _,
                        weight: _
                    }
                ))
        {
            character.world_bounds = character.posed_bounds();
        }
        changed
    }
}

/// A transform-only actor still owns its gait. Explicit action cues and the
/// player representation's simulation snapshot take precedence over this path.
fn actor_locomotion(displacement: Vec3, delta: f32) -> LocomotionSnapshot {
    let speed = if delta.is_finite() && delta > 0.0 {
        displacement.x.hypot(displacement.z) / delta
    } else {
        0.0
    };
    LocomotionSnapshot {
        state: if speed > 0.01 {
            LocomotionState::Walking
        } else {
            LocomotionState::Idle
        },
        speed,
    }
}

/// Apply the same local socket/offset contract to frame and retained cues.
fn attached_character_light(
    character: &Character,
    key: String,
    cue: &GlowCue,
) -> Option<DynamicLight> {
    let fade = if !character.runtime_visible {
        0.0
    } else if cue.fade_with_opacity {
        character.opacity
    } else {
        1.0
    };
    let position = cue
        .socket
        .as_deref()
        .and_then(|socket| character.animator.node_global(socket))
        .map_or_else(
            || character.transform.transform_point3(Vec3::from(cue.offset)),
            |node| {
                character
                    .transform
                    .mul_mat4(&node)
                    .transform_point3(Vec3::ZERO)
            },
        );
    let light = DynamicLight {
        key,
        position,
        color: cue.color,
        intensity: cue.intensity * fade,
        radius: cue.range,
        enclosure: None,
    };
    light.is_well_formed().then_some(light)
}

fn runtime_glow_is_valid(cue: &GlowCue) -> bool {
    cue.color
        .iter()
        .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
        && cue.intensity.is_finite()
        && (0.0..=crate::engine::level::MAX_GLOW_INTENSITY).contains(&cue.intensity)
        && cue.range.is_finite()
        && (crate::engine::level::MIN_GLOW_RANGE_M..=crate::engine::level::MAX_GLOW_RANGE_M)
            .contains(&cue.range)
        && cue.offset.iter().all(|value| {
            value.is_finite() && value.abs() <= crate::engine::level::MAX_GLOW_OFFSET_M
        })
        && cue
            .socket
            .as_ref()
            .is_none_or(|socket| !socket.trim().is_empty())
}

/// True when a placement matrix already matches a live pose within a
/// sub-millimetre, so a still route does not rebuild bounds every frame.
fn transforms_agree(transform: Mat4, position: Vec3, scale: f32, yaw: f32, tilt: Quat) -> bool {
    let expected = Mat4::from_scale_rotation_translation(
        Vec3::splat(scale),
        Quat::from_rotation_y(yaw).mul_quat(tilt),
        position,
    );
    let current: [f32; 16] = transform.to_cols_array();
    let expected_columns: [f32; 16] = expected.to_cols_array();
    current
        .iter()
        .zip(expected_columns.iter())
        .all(|(a, b)| (a - b).abs() <= 1.0e-4)
}

/// True when a placement's transform values can be composed safely.
fn placement_is_finite(prop: &crate::engine::level::PropDef) -> bool {
    prop.x.is_finite()
        && prop.y.is_finite()
        && prop.z.is_finite()
        && prop.rotation_degrees.is_finite()
        && prop.pitch_degrees.is_finite()
        && prop.roll_degrees.is_finite()
        && prop.scale.is_finite()
        && prop.scale > 0.0
}

/// The placement matrix of a runtime character.
///
/// `position` is a world position — the value an [`EntityFrame`] carries and
/// [`Character::set_pose`] consumes — and `base_y` is the walkable floor the
/// level places under it. The composition is the one
/// [`prop_instance_matrix`] uses for a placed prop (translate, rotate about Y,
/// scale uniformly), with the prop's floor offset already folded into
/// `position.y`: a runtime actor resolves to the same matrix a placed prop at
/// the same world point would, and never jumps when its first frame arrives.
// f32 placement arithmetic: finite inputs
fn runtime_instance_matrix(position: Vec3, base_y: f32, yaw_degrees: f32, scale: f32) -> Mat4 {
    let offset = position.y - base_y;
    let translation = Vec3::new(position.x, base_y + offset, position.z);
    Mat4::from_translation(translation)
        .mul_mat4(&Mat4::from_rotation_y(yaw_degrees.to_radians()))
        .mul_mat4(&Mat4::from_scale(Vec3::splat(scale)))
}

fn asset_bounds(asset: &LoadedPropAsset) -> Aabb {
    asset
        .model
        .bounds()
        .map_or(Aabb::EMPTY, |(min, max)| Aabb { min, max })
}
