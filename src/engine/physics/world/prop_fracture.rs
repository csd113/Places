//! Opt-in props fracture on their own first solved contact after the required release.
use glam::Vec3;

pub(super) mod bottle_contacts;
mod bottles;

const BOTTLE_FALL_M: f32 = 0.6096;

#[derive(Default)]
struct BottleFall {
    peak: Option<f32>,
    rebounding: bool,
}

impl BottleFall {
    fn sample(&mut self, height: f32) {
        if !self.rebounding && height.is_finite() {
            self.peak = Some(self.peak.map_or(height, |top| top.max(height)));
        }
    }

    fn land(&mut self, height: f32, stable: bool) -> bool {
        let peak = self.peak.take();
        let broken = peak.is_some_and(|top| top - height > BOTTLE_FALL_M);
        // Do not turn a bounce or the following settling contacts into a second
        // descent. A settled support or explicit pickup/reset can rearm it.
        self.rebounding = !stable;
        if stable {
            self.sample(height);
        }
        broken
    }
}

use crate::engine::level::PropDef;
use crate::engine::physics::{
    BodyMotion, ImpactRelease, MAX_BREAK_FRAGMENTS, MAX_PISTOL_CASINGS, PhysicsDef,
};

use super::{BodyEntry, ItemAdmission, ItemPose, ItemWorld};

const HOUSE: &str = "christmas:gingerbread_house";
const SPRUCE: &str = "christmas:snow_globe_spruce";
const VILLAGE: &str = "christmas:snow_globe_village";
const AUTHORED_ITEM_KEY_BASE: u64 = 1_u64 << 63;
const FRAGMENT_BASE: u64 = 3_u64 << 62;

#[cfg(test)]
#[path = "../../tests/pistol_casing.rs"]
mod pistol_casing_tests;
const MIN_SPEED: f32 = 2.3;
const MIN_IMPULSE: f32 = 0.06;

#[derive(Clone, Copy)]
pub struct Panel {
    pub path: &'static str,
    pub offset: [f32; 3],
    pub min: [f32; 3],
    pub max: [f32; 3],
}
#[derive(Clone, Copy)]
pub enum Breakable {
    House,
    SpruceGlobe,
    VillageGlobe,
    Bottle(BottleKind),
}

#[derive(Clone, Copy)]
pub enum BottleKind {
    Beer,
    Vodka,
    Wine,
    Gin,
    LabGlass,
}

pub fn bottle_kind(model: &str) -> Option<BottleKind> {
    match model {
        "core:beer_bottle" => Some(BottleKind::Beer),
        "core:vodka_bottle" => Some(BottleKind::Vodka),
        "core:wine_bottle" => Some(BottleKind::Wine),
        "core:gin_bottle" => Some(BottleKind::Gin),
        "laboratory:flask" | "laboratory:beaker" | "laboratory:cylinder" => {
            Some(BottleKind::LabGlass)
        }
        _ => None,
    }
}

impl Breakable {
    pub const fn panels(self) -> &'static [Panel] {
        match self {
            Self::House => &HOUSE_PARTS,
            Self::SpruceGlobe => &SPRUCE_PARTS,
            Self::VillageGlobe => &VILLAGE_PARTS,
            Self::Bottle(kind) => bottles::panels(kind),
        }
    }

    pub(crate) const fn is_bottle(self) -> bool {
        matches!(self, Self::Bottle(_))
    }

    const fn release(self) -> ImpactRelease {
        if self.is_bottle() {
            ImpactRelease::Thrown
        } else {
            ImpactRelease::Dropped
        }
    }

    const fn thresholds(self) -> (f32, f32) {
        match self {
            Self::House => (MIN_SPEED, MIN_IMPULSE),
            Self::SpruceGlobe | Self::VillageGlobe => (2.15, 0.035),
            Self::Bottle(_) => (3.6, 0.08),
        }
    }
}

pub(super) struct BreakableBody {
    kind: Breakable,
    scale: f32,
    tested: Option<u64>,
    fall: BottleFall,
    pub(super) pending: bool,
    pub(super) pieces: Vec<u64>,
}

pub fn globe(model: &str) -> bool {
    matches!(model, SPRUCE | VILLAGE)
}

pub fn authored_item_key(index: usize) -> u64 {
    AUTHORED_ITEM_KEY_BASE.saturating_add(u64::try_from(index).unwrap_or(u64::MAX))
}

pub fn eligible(prop: &PropDef) -> Option<Breakable> {
    if !prop
        .physics
        .as_ref()
        .is_some_and(PhysicsDef::allows_player_pickup)
    {
        return None;
    }
    match prop.model.as_str() {
        HOUSE => Some(Breakable::House),
        SPRUCE => Some(Breakable::SpruceGlobe),
        VILLAGE => Some(Breakable::VillageGlobe),
        model => bottle_kind(model).map(Breakable::Bottle),
    }
}

/// Companion GLBs are exact dependencies even though they are not catalog placements.
pub fn dependency_paths(
    level: &crate::engine::level::LevelDef,
) -> impl Iterator<Item = &'static str> + '_ {
    level
        .props
        .iter()
        .filter_map(eligible)
        .flat_map(|family| family.panels().iter().map(|panel| panel.path))
}

#[derive(Clone, Copy)]
pub struct BreakPlan {
    pub key: u64,
    pub pose: ItemPose,
    pub scale: f32,
    pub kind: Breakable,
}

impl BreakableBody {
    pub(super) const fn is_bottle(&self) -> bool {
        self.kind.is_bottle()
    }

    pub(super) fn sample_fall(&mut self, height: f32) {
        self.fall.sample(height);
    }

    pub(super) fn reset_fall(&mut self) {
        self.fall = BottleFall::default();
    }

    fn witness_landing(&mut self, height: f32, stable: bool) -> bool {
        let broken = self.fall.land(height, stable);
        self.pending |= broken;
        broken
    }

    pub(super) fn saved_contact(&self, release: ImpactRelease, serial: u64) -> Option<bool> {
        (release == self.kind.release()).then_some(self.tested == Some(serial))
    }

    pub(super) fn restore_contact(&mut self, release: ImpactRelease, serial: u64, tested: bool) {
        self.tested = (release == self.kind.release() && tested).then_some(serial);
        self.pending = false;
    }

    /// Called ahead of the audio-budget gate. Zero/speculative solver contacts
    /// cannot spend a release; held bodies and inherited release causes cannot
    /// trigger it. The first actual contact decides, even if it was gentle.
    pub(super) fn witness_contact(
        &mut self,
        key: u64,
        entry: &BodyEntry,
        held: bool,
        speed: f32,
        impulse: f32,
    ) -> bool {
        if !self.can_test(key, entry, held) || !impulse.is_finite() || impulse <= 0.001 {
            return false;
        }
        self.tested = Some(entry.release_serial);
        let (min_speed, min_impulse) = self.kind.thresholds();
        let qualified = speed >= min_speed && impulse >= min_impulse;
        self.pending |= qualified;
        qualified
    }
    fn can_test(&self, key: u64, entry: &BodyEntry, held: bool) -> bool {
        entry.originating_release == self.kind.release()
            && (!self.is_bottle()
                || (entry.release == ImpactRelease::Thrown
                    && entry.release_source == key
                    && entry.release_incident == entry.release_serial))
            && self.tested != Some(entry.release_serial)
            && !entry.recovery.suspended
            && !held
    }
}

pub(super) fn witness_festive_sides(
    breakables: &mut std::collections::BTreeMap<u64, BreakableBody>,
    entries: &std::collections::BTreeMap<u64, BodyEntry>,
    held: Option<u64>,
    keys: [Option<u64>; 2],
    speed: f32,
    impulse: f32,
) {
    for key in keys.into_iter().flatten() {
        if let Some(breakable) = breakables
            .get_mut(&key)
            .filter(|record| !record.is_bottle())
            && let Some(entry) = entries.get(&key)
        {
            let _qualified =
                breakable.witness_contact(key, entry, held == Some(key), speed, impulse);
        }
    }
}

impl ItemWorld {
    pub(crate) fn install_breakable(&mut self, key: u64, prop: &PropDef) {
        if let Some(kind) = eligible(prop) {
            self.register_breakable(key, kind, prop.scale);
        }
    }

    pub(crate) fn register_breakable(&mut self, key: u64, kind: Breakable, scale: f32) {
        if let Some(runtime) = self.runtime.as_mut() {
            if kind.is_bottle()
                && let Some(entry) = runtime.entries.get(&key)
                && let Some(collider) = runtime.world.colliders.get_mut(entry.collider)
            {
                use rapier3d::prelude::ActiveEvents;
                collider.set_active_events(
                    collider
                        .active_events()
                        .union(ActiveEvents::CONTACT_FORCE_EVENTS),
                );
                collider.set_contact_force_event_threshold(0.0);
            }
            drop(runtime.breakables.insert(
                key,
                BreakableBody {
                    kind,
                    scale,
                    tested: None,
                    fall: BottleFall::default(),
                    pending: false,
                    pieces: Vec::new(),
                },
            ));
        }
    }

    pub(crate) fn drain_break_plans(&mut self) -> Vec<BreakPlan> {
        let Some(runtime) = self.runtime.as_mut() else {
            return Vec::new();
        };
        runtime
            .breakables
            .iter_mut()
            .filter_map(|(&key, house)| {
                if !std::mem::take(&mut house.pending) || !house.pieces.is_empty() {
                    return None;
                }
                let entry = runtime.entries.get(&key)?;
                if entry.recovery.suspended || runtime.held.as_ref().is_some_and(|h| h.key == key) {
                    return None;
                }
                Some(BreakPlan {
                    key,
                    pose: entry.current,
                    scale: house.scale,
                    kind: house.kind,
                })
            })
            .collect()
    }

    /// Makes room for a complete breakup by retiring the oldest committed
    /// breakups first. Their disabled originals and reset records stay intact.
    /// If insufficient space can be reclaimed, nothing is retired.
    pub(crate) fn reserve_break_fragments(&mut self, count: usize) -> Result<Vec<u64>, String> {
        if count == 0 || count > MAX_BREAK_FRAGMENTS {
            return Err("prop breakup exceeds the fragment reserve".into());
        }
        let runtime = self
            .runtime
            .as_ref()
            .ok_or("prop breakup has no physics world")?;
        let needed = runtime
            .break_fragment_count
            .saturating_add(count)
            .saturating_sub(MAX_BREAK_FRAGMENTS);
        if needed == 0 {
            return Ok(Vec::new());
        }
        let mut breakups: Vec<_> = runtime
            .breakables
            .values()
            .map(|record| &record.pieces)
            .filter(|pieces| pieces.iter().any(|key| runtime.entries.contains_key(key)))
            .collect();
        breakups.sort_unstable_by_key(|pieces| pieces.first().copied());
        let mut retired = Vec::new();
        for pieces in breakups {
            retired.extend(
                pieces
                    .iter()
                    .copied()
                    .filter(|key| runtime.entries.contains_key(key)),
            );
            if retired.len() >= needed {
                break;
            }
        }
        if retired.len() < needed {
            return Err("not enough committed fracture debris to retire".into());
        }
        for &key in &retired {
            let _removed = self.remove(key);
        }
        Ok(retired)
    }

    pub(crate) fn next_fragment_key(&mut self) -> Option<u64> {
        let runtime = self.runtime.as_mut()?;
        let key = runtime.next_break_fragment;
        runtime.next_break_fragment = key.checked_add(1)?;
        (!runtime.entries.contains_key(&key)).then_some(key)
    }

    pub(crate) fn reserve_pistol_casing(&mut self) -> Result<Vec<u64>, String> {
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        let serial_solver_pool = crate::engine::runtime_work::serial_pool()?;
        let runtime = self.initialize(
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            serial_solver_pool,
        );
        if runtime.pistol_casings.len() >= MAX_PISTOL_CASINGS
            && let Some(&(oldest, _)) = runtime.pistol_casings.front()
        {
            // Removing the body also unlinks it from the casing queue.
            if !self.remove(oldest) {
                return Err(format!("Failed to retire pistol casing {oldest}"));
            }
            return Ok(vec![oldest]);
        }
        Ok(Vec::new())
    }

    pub(crate) fn spawn_pistol_fragment(
        &mut self,
        key: u64,
        position: Vec3,
        velocity: Vec3,
    ) -> Result<(), String> {
        let half = Vec3::new(0.008, 0.014, 0.008);
        let settings = PhysicsDef {
            motion: BodyMotion::Dynamic,
            mass_kg: 0.018,
            friction: 0.64,
            restitution: 0.28,
            pickup: false,
            ..PhysicsDef::default()
        };
        self.spawn_with_admission(
            key,
            &settings,
            (Vec3::new(-0.008, -0.014, -0.008), half),
            ItemPose {
                position,
                rotation: glam::Quat::IDENTITY,
            },
            1.0,
            ItemAdmission::PistolCasing,
        )?;
        if self.set_fixture_velocity(key, velocity, Vec3::new(3.0, 6.0, 8.0))
            && let Some(runtime) = self.runtime.as_mut()
        {
            runtime.pistol_casings.push_back((key, false));
            return Ok(());
        }
        let _removed = self.remove(key);
        Err("Casing failed velocity setup".into())
    }

    pub(crate) fn retire_pistol_casings(&mut self) -> Vec<u64> {
        let mut retired = Vec::new();
        if let Some(runtime) = self.runtime.as_mut() {
            retired.extend(runtime.pistol_casings.drain(..).map(|(key, _)| key));
        }
        for key in &retired {
            let _removed = self.remove(*key);
        }
        retired
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Shard offsets, masses and emission velocities derive from bounded reviewed assets."
    )]
    pub(crate) fn spawn_break_fragment(
        &mut self,
        key: u64,
        plan: BreakPlan,
        panel: Panel,
    ) -> Result<ItemPose, String> {
        let mass = self
            .runtime
            .as_ref()
            .and_then(|r| {
                r.entries
                    .get(&plan.key)
                    .and_then(|e| r.world.bodies.get(e.body))
            })
            .map_or(0.3, rapier3d::prelude::RigidBody::mass);
        let velocity = self
            .body_pose_velocity(plan.key)
            .map_or(Vec3::ZERO, |(_, v)| v);
        let offset = Vec3::from_array(panel.offset);
        let mut direction = plan
            .pose
            .rotation
            .mul_vec3(Vec3::new(offset.x, 0.0, offset.z));
        direction.y = 0.0;
        direction = direction.normalize_or_zero();
        let position = plan.pose.position
            + plan.pose.rotation.mul_vec3(offset * plan.scale)
            + direction * (0.014 * plan.scale)
            + Vec3::Y * (0.035 * plan.scale);
        let model_min = Vec3::from_array(panel.min);
        let model_max = Vec3::from_array(panel.max);
        let center = (model_min + model_max) * 0.5;
        let half = ((model_max - model_min) * Vec3::new(0.47, 0.31, 0.47)).max(Vec3::splat(0.006));
        let settings = PhysicsDef {
            motion: BodyMotion::Dynamic,
            mass_kg: (mass / f32::from(u16::try_from(plan.kind.panels().len()).unwrap_or(1)))
                .max(0.001),
            friction: 0.75,
            restitution: 0.08,
            pickup: false,
            ..PhysicsDef::default()
        };
        self.spawn_with_admission(
            key,
            &settings,
            (center - half, center + half),
            ItemPose {
                position,
                rotation: plan.pose.rotation,
            },
            plan.scale,
            ItemAdmission::BreakFragment,
        )?;
        let scatter = velocity.clamp_length_max(1.1) * 0.25 + direction * 0.37 + Vec3::Y * 0.34;
        let spin = direction.cross(Vec3::Y) * 1.8;
        if !self.set_fixture_velocity(key, scatter, spin) {
            let _retired = self.remove(key);
            return Err("Fracture piece failed velocity setup".into());
        }
        Ok(ItemPose {
            position,
            rotation: plan.pose.rotation,
        })
    }

    /// Keeps a dormant ownership record for ordinary group reset, but no
    /// enabled original body, pickup, trigger occupant or rendered geometry.
    pub(crate) fn commit_break(&mut self, key: u64, pieces: Vec<u64>) -> bool {
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        let Some(entry) = runtime.entries.get_mut(&key) else {
            return false;
        };
        let Some(house) = runtime.breakables.get_mut(&key) else {
            return false;
        };
        if pieces.is_empty() || !house.pieces.is_empty() || entry.recovery.suspended {
            return false;
        }
        let Some(body) = runtime.world.bodies.get_mut(entry.body) else {
            return false;
        };
        let Some(collider) = runtime.world.colliders.get_mut(entry.collider) else {
            return false;
        };
        body.set_enabled(false);
        collider.set_enabled(false);
        entry.recovery.suspended = true;
        house.pieces = pieces;
        if house.is_bottle() {
            for queued in &mut runtime.impacts {
                if queued.bottle_breaks.contains(&Some(key)) {
                    queued.audio = super::ImpactAudio::ReplacedByShatter;
                }
            }
        }
        runtime.request_fracture_query_refresh();
        runtime.populate_counts(&mut self.stats);
        true
    }

    /// The shared fracture update admits, retires and rolls back using
    /// handles and registries, never spatial queries. Publish once on exit
    /// so the next gameplay query sees only committed surviving shards.
    pub(crate) fn with_fracture_queries_deferred<T>(
        &mut self,
        update: impl FnOnce(&mut Self) -> T,
    ) -> T {
        if let Some(runtime) = self.runtime.as_mut() {
            debug_assert!(
                runtime.pending_fracture_queries.is_none(),
                "nested fracture update"
            );
            runtime.pending_fracture_queries = Some(false);
        }
        let result = update(self);
        if let Some(runtime) = self.runtime.as_mut()
            && runtime.pending_fracture_queries.take() == Some(true)
        {
            runtime.refresh_queries();
        }
        result
    }

    pub(crate) fn drain_fragment_retirements(&mut self) -> Vec<u64> {
        self.runtime
            .as_mut()
            .map_or_else(Vec::new, |r| std::mem::take(&mut r.retired_break_parts))
    }
}

pub(super) const fn first_fragment_key() -> u64 {
    FRAGMENT_BASE
}

const HOUSE_PARTS: [Panel; 7] = [
    Panel {
        path: "environments/christmas/props/gingerbread_house_piece_base.glb",
        offset: [0.0, 0.0, 0.0],
        min: [-0.176_5, 0.0, -0.142],
        max: [0.176_5, 0.038_982_5, 0.142],
    },
    Panel {
        path: "environments/christmas/props/gingerbread_house_piece_front.glb",
        offset: [0.0, 0.033, 0.115_201],
        min: [-0.154_211_9, 0.0, -0.020_201_3],
        max: [0.154_211_9, 0.281, 0.020_201_3],
    },
    Panel {
        path: "environments/christmas/props/gingerbread_house_piece_back.glb",
        offset: [0.0, 0.033, -0.114_482],
        min: [-0.154_211_9, 0.0, -0.019_481_6],
        max: [0.154_211_9, 0.281, 0.019_481_6],
    },
    Panel {
        path: "environments/christmas/props/gingerbread_house_piece_side_left.glb",
        offset: [-0.145, 0.033_5, 0.0],
        min: [-0.013_5, 0.0, -0.099_5],
        max: [0.013_5, 0.147, 0.099_5],
    },
    Panel {
        path: "environments/christmas/props/gingerbread_house_piece_side_right.glb",
        offset: [0.145, 0.033_5, 0.0],
        min: [-0.013_5, 0.0, -0.099_5],
        max: [0.013_5, 0.147, 0.099_5],
    },
    Panel {
        path: "environments/christmas/props/gingerbread_house_piece_roof_left.glb",
        offset: [-0.082_67, 0.183, 0.0],
        min: [-0.088_330_2, 0.0, -0.133_743_5],
        max: [0.088_330_2, 0.141_103_7, 0.133_743_5],
    },
    Panel {
        path: "environments/christmas/props/gingerbread_house_piece_roof_right.glb",
        offset: [0.082_67, 0.183, 0.0],
        min: [-0.088_330_2, 0.0, -0.133_743_5],
        max: [0.088_330_2, 0.159, 0.133_743_5],
    },
];
const SHARD_FRONT: Panel = Panel {
    path: "environments/christmas/props/snow_globe_shard_front.glb",
    offset: [-0.022, 0.071, 0.07],
    min: [-0.035, 0.0, -0.006_783],
    max: [0.035, 0.073, 0.006_783],
};
const SHARD_BACK: Panel = Panel {
    path: "environments/christmas/props/snow_globe_shard_back.glb",
    offset: [0.02, 0.082, -0.066],
    min: [-0.031_5, 0.0, -0.010_143],
    max: [0.031_5, 0.063, 0.010_143],
};
const SHARD_RIGHT: Panel = Panel {
    path: "environments/christmas/props/snow_globe_shard_right.glb",
    offset: [0.069, 0.081, 0.008],
    min: [-0.031, 0.0, -0.005_346],
    max: [0.031, 0.049, 0.005_346],
};
const SHARD_LEFT: Panel = Panel {
    path: "environments/christmas/props/snow_globe_shard_left.glb",
    offset: [-0.075, 0.087, -0.011],
    min: [-0.028, 0.0, -0.005_381],
    max: [0.028, 0.051, 0.005_381],
};
const SPRUCE_PARTS: [Panel; 5] = [
    Panel {
        path: "environments/christmas/props/snow_globe_spruce_broken_base.glb",
        offset: [0.0, 0.0, 0.0],
        min: [-0.101, 0.0, -0.101_851],
        max: [0.101, 0.161_01, 0.101_851],
    },
    SHARD_FRONT,
    SHARD_BACK,
    SHARD_RIGHT,
    SHARD_LEFT,
];
const VILLAGE_PARTS: [Panel; 5] = [
    Panel {
        path: "environments/christmas/props/snow_globe_village_broken_base.glb",
        offset: [0.0, 0.0, 0.0],
        min: [-0.101, 0.0, -0.101_851],
        max: [0.101, 0.157, 0.101_851],
    },
    SHARD_FRONT,
    SHARD_BACK,
    SHARD_RIGHT,
    SHARD_LEFT,
];

#[cfg(test)]
#[path = "../../tests/bottle_fractures.rs"]
mod tests;

pub(super) fn queue_casing_contact(
    casings: &mut std::collections::VecDeque<(u64, bool)>,
    impacts: &mut std::collections::VecDeque<super::QueuedImpact>,
    keys: [Option<u64>; 2],
    contact: &rapier3d::prelude::ContactPair,
    colliders: &rapier3d::prelude::ColliderSet,
) -> bool {
    let Some((key, sounded)) = casings
        .iter_mut()
        .find(|(key, _)| keys.contains(&Some(*key)))
    else {
        return false;
    };
    // The tiny casing can complete its first collision in a CCD substep. The
    // settled supporting manifold still provides a reliable, once-only cue.
    let is_first = keys.first().copied().flatten() == Some(*key);
    let support = contact.manifolds().iter().any(|manifold| {
        let toward_floor = if is_first {
            -manifold.data.normal.y
        } else {
            manifold.data.normal.y
        };
        toward_floor > 0.6 && !manifold.data.solver_contacts.is_empty()
    });
    if *sounded || !support {
        return true;
    }
    let handle = if is_first {
        contact.collider1
    } else {
        contact.collider2
    };
    if let Some(collider) = colliders.get(handle) {
        *sounded = true;
        if impacts.len() == super::MAX_IMPACTS {
            let _old = impacts.pop_front();
        }
        impacts.push_back(super::QueuedImpact {
            event: super::ImpactEvent {
                key: *key,
                release: ImpactRelease::Natural,
                causal_source: *key,
                incident: 0,
                other_key: None,
                position: super::point(collider.translation()),
                impulse: contact.total_impulse_magnitude(),
                speed: 0.0,
                strength: 0.35,
                surface: super::SurfaceMaterial::Metal,
            },
            audio: super::ImpactAudio::PistolCasing,
            bottle_breaks: [None, None],
        });
    }
    true
}
