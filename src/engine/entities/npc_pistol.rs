//! Explicit, per-instance NPC pistol policy. Navigation remains owned by AI.
use super::{EntityHandle, EntityWorld, WorldCommand, WorldContext};
use crate::engine::{
    level::{ComponentDef, LevelDef},
    rules::pistol,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};

pub const MAX_TARGETS: usize = 24;
pub const MAX_HOLDERS: usize = 16;
const SHOT_INTERVAL: f32 = 0.65;
const NPC_RANGE: f32 = 20.0;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Definition {
    pub enabled: bool,
    pub targets: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct State {
    definition: Definition,
    cooldown: f32,
}

impl State {
    pub(super) const fn new(definition: Definition) -> Self {
        Self {
            definition,
            cooldown: 0.0,
        }
    }
}

#[must_use]
pub fn required(level: &LevelDef) -> bool {
    level.tools.pistol || used(level) || crate::engine::level::zombie_horde::robot_rewards(level)
}

#[must_use]
pub fn used(level: &LevelDef) -> bool {
    level
        .props
        .iter()
        .map(|prop| prop.components.as_slice())
        .chain(
            level
                .spawn_templates
                .iter()
                .map(|template| template.components.as_slice()),
        )
        .flatten()
        .any(|component| matches!(component, ComponentDef::NpcPistol(_)))
}

/// # Errors
/// Rejects incompatible rigs, competing animation owners and malformed target lists.
pub fn validate(level: &LevelDef) -> Result<(), String> {
    if level
        .doors
        .iter()
        .flat_map(|door| &door.components)
        .any(|component| matches!(component, ComponentDef::NpcPistol(_)))
    {
        return Err("NPC pistol components belong to compatible NPCs".into());
    }
    let pickups = level
        .props
        .iter()
        .filter(|prop| pistol::is_pickup(level, prop));
    if pickups.clone().count() > pistol::MAX_PICKUPS {
        return Err("Too many starter pistol magazines (limit 24)".into());
    }
    if pickups.clone().any(|prop| {
        prop.solid
            || prop.physics.is_some()
            || prop.shadow_only
            || prop.float.is_some()
            || prop.span.is_some()
            || !prop.components.is_empty()
    }) {
        return Err(
            "A starter pistol magazine pickup must use an ordinary non-solid placement".into(),
        );
    }
    let placements = level.props.iter().map(|prop| {
        (
            prop.model.as_str(),
            &prop.components,
            prop.shadow_only || prop.physics.is_some() || prop.feltling.is_some(),
        )
    });
    let templates = level.spawn_templates.iter().map(|template| {
        (
            template.model.as_str(),
            &template.components,
            template.shadow_only,
        )
    });
    let mut holders = 0_usize;
    for (model, components, hidden) in placements.chain(templates) {
        let Some(definition) = components.iter().find_map(|component| {
            if let ComponentDef::NpcPistol(definition) = component {
                Some(definition)
            } else {
                None
            }
        }) else {
            continue;
        };
        holders = holders.saturating_add(1);
        if holders > MAX_HOLDERS {
            return Err("Too many authored NPC pistol holders (limit 16)".into());
        }
        if hidden
            || !matches!(model, "mannequin" | "core:mannequin_black")
            || !components
                .iter()
                .any(|component| matches!(component, ComponentDef::Ai(_)))
            || components
                .iter()
                .any(|component| matches!(component, ComponentDef::Carry(_)))
        {
            return Err(
                "NPC pistol requires a visible navigating mannequin without a carry capability"
                    .into(),
            );
        }
        let mut seen = std::collections::BTreeSet::new();
        if definition.targets.len() > MAX_TARGETS
            || definition.targets.iter().any(|id| {
                matches!(id.as_str(), "player" | "player:avatar:local")
                    || id.len() > 128
                    || !crate::engine::assets::is_valid_asset_id(id)
                    || !seen.insert(id)
            })
        {
            return Err("NPC pistol targets must be up to 24 unique NPC instance IDs".into());
        }
    }
    Ok(())
}

impl EntityWorld {
    pub(super) fn reset_npc_pistols(&mut self) {
        for (_, state) in self.components.pistols.iter_mut() {
            state.cooldown = 0.0;
        }
    }

    pub(super) fn npc_has_pistol(&self, id: &str) -> bool {
        self.handle_of(id)
            .is_some_and(|handle| self.components.pistols.contains(handle))
    }

    pub fn npc_pistol_holders(&self) -> impl Iterator<Item = (EntityHandle, &str)> {
        self.npc_pistol_poses().map(|(handle, id, _)| (handle, id))
    }

    /// Time since the last committed shot, capped at the firing interval.
    pub(crate) fn npc_pistol_poses(&self) -> impl Iterator<Item = (EntityHandle, &str, f32)> {
        self.components
            .pistols
            .iter()
            .filter_map(|(handle, state)| {
                let id = self.id_of(handle)?;
                self.eligible_pistol_npc(handle).then_some((
                    handle,
                    id,
                    SHOT_INTERVAL - state.cooldown,
                ))
            })
    }

    fn eligible_pistol_npc(&self, handle: EntityHandle) -> bool {
        self.components.ais.contains(handle)
            && self.components.renderables.contains(handle)
            && self.frame_opacity(handle) > 0.0
            && (self.health_handle_is_immortal(handle)
                || self
                    .health_for_handle(handle)
                    .is_some_and(|health| !health.is_dead()))
            && self
                .id_of(handle)
                .is_some_and(|id| !self.physics_actors.contains_key(id))
    }

    pub(super) fn tick_npc_pistols(&mut self, context: &WorldContext<'_>) {
        if !self.health_settings.enabled || self.components.pistols.iter().next().is_none() {
            return;
        }
        let mut active = Vec::new();
        for (handle, pistol) in self.components.pistols.iter_mut() {
            pistol.cooldown = (pistol.cooldown - context.delta_seconds).max(0.0);
            if pistol.definition.enabled
                && !pistol.definition.targets.is_empty()
                && active.len() < MAX_HOLDERS
            {
                active.push((handle, pistol.cooldown <= 0.0));
            }
        }
        for (source, ready) in active {
            let selected = self.components.pistols.get(source).and_then(|state| {
                self.choose_pistol_target(
                    source,
                    context,
                    state
                        .definition
                        .targets
                        .iter()
                        .filter_map(|id| self.handle_of(id)),
                )
            });
            if let Some((target, origin, aim)) = selected {
                let Some(source_id) = self.id_of(source).map(str::to_string) else {
                    continue;
                };
                self.ai.set_combat_facing(&source_id, aim);
                if !ready {
                    continue;
                }
                self.fire_npc_shot(source, source_id, target, origin, aim);
            }
        }
    }

    fn fire_npc_shot(
        &mut self,
        source: EntityHandle,
        source_id: String,
        target: EntityHandle,
        origin: Vec3,
        aim: Vec3,
    ) {
        let Some(target_id) = self.id_of(target).map(str::to_string) else {
            return;
        };
        if let Some(state) = self.components.pistols.get_mut(source) {
            state.cooldown = SHOT_INTERVAL;
        }
        let _damage = self.apply_pistol_hit(target);
        self.commands.push(WorldCommand::NpcPistolShot {
            source: source_id,
            target: target_id,
            origin,
            aim,
        });
    }

    /// The Horde run supplies only living, accessible opponents, independently
    /// of static NPC target lists. Consume a round only for a committed shot.
    pub(super) fn companion_shot(
        &mut self,
        source: EntityHandle,
        id: &str,
        context: &WorldContext<'_>,
        opponents: impl Iterator<Item = EntityHandle>,
    ) -> bool {
        let Some((target, origin, aim)) = self.choose_pistol_target(source, context, opponents)
        else {
            return false;
        };
        self.ai.set_combat_facing(id, aim);
        if self
            .components
            .pistols
            .get(source)
            .is_none_or(|state| state.cooldown > 0.0)
        {
            return false;
        }
        self.fire_npc_shot(source, id.to_owned(), target, origin, aim);
        true
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "A bounded eye offset and normalized projection test finite entity positions."
    )]
    fn choose_pistol_target(
        &self,
        source: EntityHandle,
        context: &WorldContext<'_>,
        targets: impl Iterator<Item = EntityHandle>,
    ) -> Option<(EntityHandle, Vec3, Vec3)> {
        if !self.eligible_pistol_npc(source) {
            return None;
        }
        let position = |handle| {
            self.components
                .transforms
                .get(handle)
                .map(|transform| transform.position)
        };
        let origin = position(source)? + Vec3::Y * 1.22;
        targets
            .filter_map(|target| {
                if target == source
                    || self.health_handle_is_immortal(target)
                    || !self.eligible_pistol_npc(target)
                {
                    return None;
                }
                let aim = position(target)? + Vec3::Y * 1.16;
                let distance = origin.distance_squared(aim);
                if !(0.04..=NPC_RANGE.powi(2)).contains(&distance) {
                    return None;
                }
                Some((target, aim, distance))
            })
            .filter(|(target, aim, distance)| {
                self.pistol_sight_clear(context, source, *target, origin, *aim, *distance)
            })
            .min_by(|(_, _, left), (_, _, right)| left.total_cmp(right))
            .map(|(target, aim, _)| (target, origin, aim))
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "The segment length is strictly positive and all positions are live finite transforms."
    )]
    fn pistol_sight_clear(
        &self,
        context: &WorldContext<'_>,
        source: EntityHandle,
        target: EntityHandle,
        origin: Vec3,
        aim: Vec3,
        distance: f32,
    ) -> bool {
        if !crate::engine::ai::perception::sight_clear_with_solids(
            context.index,
            context.walls,
            self.door_colliders(),
            &self.item_obstacles.all,
            origin,
            aim,
            false,
        ) {
            return false;
        }
        let segment = aim - origin;
        let overlaps = |position: Vec3, half: f32, height: f32| {
            let center = position + Vec3::Y * height * 0.5;
            let fraction = (center - origin).dot(segment) / distance;
            let nearest = origin.lerp(aim, fraction.clamp(0.0, 1.0));
            let offset = nearest - center;
            offset.y.abs() < height * 0.5 && offset.x.hypot(offset.z) < half
        };
        !overlaps(context.feet, context.body_half, context.body_height)
            && !self.components.nav_agents.iter().any(|(handle, body)| {
                handle != source
                    && handle != target
                    && self.eligible_pistol_npc(handle)
                    && self
                        .components
                        .transforms
                        .get(handle)
                        .is_some_and(|transform| {
                            overlaps(transform.position, body.radius, body.height)
                        })
            })
    }
}
