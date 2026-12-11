//! Movable contact-shadow admission and floor-footprint ranking.

use std::sync::{Arc, Weak};

use glam::{Vec2, Vec3};

use super::lightmap::LightmapTexel;
use super::transport::TransportScene;
use crate::engine::level::LevelSurfaces;
use crate::engine::materials::AlphaMode;
use crate::engine::spatial::{Aabb, Frustum};

/// A soft projected bounds shadow for a movable opaque subject. This is a
/// floor receiver approximation, not a mesh silhouette or shadow map.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactShadow {
    pub position_floor: [f32; 4],
    pub radius_height: [f32; 4],
    pub incoming: [f32; 4],
    pub receiver_plane: [f32; 4],
}

#[derive(Clone, Copy)]
pub(in crate::engine) enum ContactProjection {
    /// A soft projection of the whole movable body.
    Midpoint,
    /// A ground contact, projected only across the gap below the posed base.
    Base,
    /// A tight footprint for small floor debris, fading close to its support.
    Compact,
}

pub(in crate::engine) fn eligible_caster(
    visible: bool,
    mut alpha_modes: impl Iterator<Item = AlphaMode>,
) -> bool {
    visible && alpha_modes.any(|alpha| alpha != AlphaMode::Blend)
}

struct ContactFloor {
    y: f32,
    ramp: Option<usize>,
    normal: Option<Vec3>,
}

impl ContactFloor {
    fn normal(&mut self, surfaces: &LevelSurfaces<'_>) -> Vec3 {
        let ramp = self.ramp;
        *self.normal.get_or_insert_with(|| {
            ramp.and_then(|index| surfaces.ramp_at_index(index))
                .map_or(Vec3::Y, |receiver| {
                    let gradient = receiver.rise() / receiver.length().max(0.001);
                    match receiver.axis() {
                        crate::engine::level::WallAxis::X => Vec3::new(-gradient, 1.0, 0.0),
                        crate::engine::level::WallAxis::Z => Vec3::new(0.0, 1.0, -gradient),
                    }
                    .normalize_or(Vec3::Y)
                })
        })
    }
}

struct FloorSample {
    key: [u32; 3],
    floor: Option<ContactFloor>,
}

/// Floor samples for the installed level, retained only for the previous frame's
/// query slots. Every reuse checks the exact centre X/Z and caster top, so moved,
/// removed, reordered and newly visible subjects need no separate identity map.
#[derive(Default)]
pub(in crate::engine) struct ContactFloorCache {
    samples: Vec<FloorSample>,
    scene: Weak<TransportScene>,
    view: Option<([u32; 3], [[u32; 4]; 6])>,
    relevance: Vec<VisibilitySample>,
}

struct VisibilitySample {
    footprint: [[u32; 4]; 4],
    distance: Option<f32>,
}

impl ContactFloorCache {
    /// A newly installed level can replace geometry even when its ID is unchanged.
    pub(in crate::engine) fn clear(&mut self) {
        self.samples.clear();
        self.relevance.clear();
        self.view = None;
        self.scene = Weak::new();
    }

    // Cache one previous frame only. The weak reference prevents allocation
    // address reuse from aliasing a rebuilt immutable transport scene.
    fn begin_view(&mut self, scene: &Arc<TransportScene>, eye: Vec3, frustum: &Frustum) {
        let view = (eye.to_array().map(f32::to_bits), frustum.plane_bits());
        let current = Arc::downgrade(scene);
        if self.view != Some(view) || !Weak::ptr_eq(&current, &self.scene) {
            self.relevance.clear();
            self.view = Some(view);
            self.scene = current;
        }
    }

    fn visibility(
        &mut self,
        slot: usize,
        shadow: ContactShadow,
        compute: impl FnOnce() -> Option<f32>,
    ) -> Option<f32> {
        let footprint = [
            shadow.position_floor,
            shadow.radius_height,
            shadow.incoming,
            shadow.receiver_plane,
        ]
        .map(|values| values.map(f32::to_bits));
        if let Some(old) = self.relevance.get(slot)
            && old.footprint == footprint
        {
            return old.distance;
        }
        let distance = compute();
        let sample = VisibilitySample {
            footprint,
            distance,
        };
        if let Some(prior) = self.relevance.get_mut(slot) {
            *prior = sample;
        } else {
            self.relevance.push(sample);
        }
        distance
    }

    fn sample(
        &mut self,
        slot: usize,
        surfaces: &LevelSurfaces<'_>,
        query: [f32; 3],
    ) -> (Option<&mut ContactFloor>, bool) {
        let key = query.map(f32::to_bits);
        let hit = self
            .samples
            .get(slot)
            .is_some_and(|sample| sample.key == key);
        if !hit {
            let floor = contact_floor(surfaces, query);
            let sample = FloorSample { key, floor };
            if let Some(slot_entry) = self.samples.get_mut(slot) {
                *slot_entry = sample;
            } else {
                self.samples.push(sample);
            }
        }
        (
            self.samples
                .get_mut(slot)
                .and_then(|sample| sample.floor.as_mut()),
            hit,
        )
    }
}

/// Evaluates contacts in caller order within the caller's fixed slot budget.
#[must_use]
pub(in crate::engine) fn rank_contact_shadows<const SLOTS: usize>(
    subjects: impl Iterator<Item = (Aabb, Option<LightmapTexel>, ContactProjection)>,
    surfaces: &LevelSurfaces<'_>,
    floors: &mut ContactFloorCache,
    eye: Vec3,
    frustum: &Frustum,
    scene: Option<&Arc<TransportScene>>,
    trace: bool,
) -> ([Option<ContactShadow>; SLOTS], usize) {
    use std::time::{Duration, Instant};

    let Some(transport) = scene else {
        floors.clear();
        return ([None; SLOTS], 0);
    };
    floors.begin_view(transport, eye, frustum);
    let mut projected_count = 0_usize;
    let mut inputs = 0_usize;
    let mut grounded = 0_usize;
    let mut relevant = 0_usize;
    let mut floor_time = Duration::ZERO;
    let mut relevance_time = Duration::ZERO;
    let mut floor_queries = 0_usize;
    let mut floor_hits = 0_usize;
    let candidates = subjects.filter_map(|(bounds, sample, projection)| {
        let floor_started = trace.then(Instant::now);
        let cache = &mut *floors;
        let queries = &mut floor_queries;
        let hits = &mut floor_hits;
        let projected = project_contact(
            bounds,
            sample.map_or([0.0, 1.0, 0.0], |texel| texel.direction),
            projection,
            surfaces,
            move |query| {
                let (floor, hit) = cache.sample(*queries, surfaces, query);
                *queries = queries.saturating_add(1);
                if trace && hit {
                    *hits = hits.saturating_add(1);
                }
                floor
            },
        );
        if let Some(started) = floor_started {
            floor_time = floor_time.saturating_add(started.elapsed());
            inputs = inputs.saturating_add(1);
        }
        let shadow = projected?;
        let relevance_started = trace.then(Instant::now);
        let distance = floors.visibility(projected_count, shadow, || {
            contact_relevance(shadow, eye, frustum, Some(transport))
        });
        projected_count = projected_count.saturating_add(1);
        if let Some(started) = relevance_started {
            relevance_time = relevance_time.saturating_add(started.elapsed());
            grounded = grounded.saturating_add(1);
            relevant = relevant.saturating_add(usize::from(distance.is_some()));
        }
        distance.map(|value| (shadow, value))
    });
    let ranked = select_contact_shadows(candidates);
    floors.samples.truncate(floor_queries);
    floors.relevance.truncate(projected_count);
    if trace {
        crate::engine::logging::info(format!(
            "[contact-cpu] inputs={inputs} grounded={grounded} relevant={relevant} slots={} floor_queries={floor_queries} floor_hits={floor_hits} floor_projection_ms={:.6} relevance_ms={:.6}",
            ranked.1,
            floor_time.as_secs_f64() * 1_000.0_f64,
            relevance_time.as_secs_f64() * 1_000.0_f64,
        ));
    }
    ranked
}

#[must_use]
#[cfg(test)]
fn contact_shadow(
    bounds: Aabb,
    surfaces: &LevelSurfaces<'_>,
    incoming: [f32; 3],
    projection: ContactProjection,
) -> Option<ContactShadow> {
    let mut cached_floor = None;
    let floor = &mut cached_floor;
    project_contact(bounds, incoming, projection, surfaces, move |query| {
        *floor = contact_floor(surfaces, query);
        floor.as_mut()
    })
}

/// A wholly buried subject cannot shade a floor above it, and stacked
/// storeys retain their own support.
fn contact_floor(surfaces: &LevelSurfaces<'_>, [x, z, top]: [f32; 3]) -> Option<ContactFloor> {
    let (offset, ramp) = surfaces.walkable_offset_and_ramp_at(x, z);
    let y = surfaces
        .rooms()
        .iter()
        .filter(|room| room.contains(x, z))
        .map(|room| room.floor_y + offset)
        .filter(|floor| floor.is_finite() && *floor < top)
        .max_by(f32::total_cmp)?;
    Some(ContactFloor {
        y,
        ramp,
        normal: None,
    })
}

fn project_contact<'a>(
    bounds: Aabb,
    incoming: [f32; 3],
    projection: ContactProjection,
    surfaces: &LevelSurfaces<'_>,
    receiver: impl FnOnce([f32; 3]) -> Option<&'a mut ContactFloor>,
) -> Option<ContactShadow> {
    let minimum = Vec3::from_array(bounds.min);
    let maximum = Vec3::from_array(bounds.max);
    if !minimum.is_finite() || !maximum.is_finite() {
        return None;
    }
    let centre = minimum.lerp(maximum, 0.5);
    let floor = receiver([centre.x, centre.z, maximum.y])?;
    let floor_y = floor.y;
    let half = Vec3::new(
        (maximum.x - minimum.x) * 0.5,
        (maximum.y - minimum.y) * 0.5,
        (maximum.z - minimum.z) * 0.5,
    );
    if !half.is_finite() || half.min_element() <= 0.0 {
        return None;
    }
    let incoming_direction = Vec3::from_array(incoming).normalize_or(Vec3::Y);
    // Residual probes can be dominated by light bouncing up from the floor.
    // That below-receiver lobe cannot project a cast shadow down onto the
    // same floor. Keep its ambient grounding footprint beneath the subject.
    let direction = if incoming_direction.y > 0.0 {
        incoming_direction
    } else {
        Vec3::Y
    };
    let compact = matches!(projection, ContactProjection::Compact);
    let max_gap = if compact { 0.08 } else { 0.5 };
    let grounded = (1.0 - (minimum.y - floor_y).max(0.0) / max_gap).clamp(0.0, 1.0);
    if grounded <= 0.0 {
        return None;
    }
    let normal = floor.normal(surfaces);
    let support = Vec3::new(centre.x, floor_y, centre.z);
    // The prepared light moment can point sideways, even near planted feet.
    // Projecting the torso height moves the entire soft contact off the feet.
    // A raised base can still cast away from the source across its air gap.
    let projection_y = match projection {
        ContactProjection::Midpoint => centre.y,
        ContactProjection::Base | ContactProjection::Compact => minimum.y,
    };
    let height = (projection_y - floor_y).max(0.0);
    let (minimum_radius, base_padding, spread) = if compact {
        (0.004, 0.006, 0.05)
    } else {
        (0.05, 0.08, 0.15)
    };
    let padding = height.mul_add(spread, base_padding);
    let radius_x = half.x.max(minimum_radius) + padding;
    let radius_z = half.z.max(minimum_radius) + padding;
    Some(ContactShadow {
        position_floor: [centre.x, projection_y, centre.z, floor_y],
        radius_height: [radius_x, radius_z, minimum.y, maximum.y],
        incoming: [direction.x, direction.y, direction.z, grounded],
        receiver_plane: [normal.x, normal.y, normal.z, -normal.dot(support)],
    })
}

/// Rank actual floor footprints, rather than object insertion order. Five
/// receiver samples retain a shadow whose subject is offscreen or occluded
/// while its floor footprint is visible. World clipping also keeps a hidden
/// subject's footprint from claiming relevance through a wall. The finite
/// scene/object limits bound this CPU work; no lighting solve is performed.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Validated finite contact uniforms use floating-point vector arithmetic."
)]
fn contact_relevance(
    shadow: ContactShadow,
    eye: Vec3,
    frustum: &crate::engine::spatial::Frustum,
    scene: Option<&crate::engine::lighting::transport::TransportScene>,
) -> Option<f32> {
    let transport = scene?;
    let centre = Vec3::from_array(shadow.position_floor[..3].try_into().ok()?);
    let support = Vec3::new(centre.x, shadow.position_floor[3], centre.z);
    let normal = Vec3::from_array(shadow.receiver_plane[..3].try_into().ok()?);
    let height = (centre.y - support.y).max(0.0);
    let direction = Vec3::from_array(shadow.incoming[..3].try_into().ok()?);
    let projection = -direction * height / direction.y.max(0.35);
    let radius = Vec2::new(shadow.radius_height[0], shadow.radius_height[1]);
    let on_plane = |x: f32, z: f32| {
        let y = -(normal
            .x
            .mul_add(x, normal.z.mul_add(z, shadow.receiver_plane[3])))
            / normal.y;
        Vec3::new(x, y, z)
    };
    let projected = on_plane(support.x + projection.x, support.z + projection.z);
    let extent = Vec3::new(
        radius.x * 1.8,
        (normal.x.abs().mul_add(radius.x, normal.z.abs() * radius.y) * 1.8 / normal.y) + 0.03,
        radius.y * 1.8,
    );
    if !frustum.intersects_aabb(&crate::engine::spatial::Aabb {
        min: (projected - extent).to_array(),
        max: (projected + extent).to_array(),
    }) {
        return None;
    }
    [
        glam::Vec2::ZERO,
        glam::Vec2::new(radius.x, 0.0),
        glam::Vec2::new(-radius.x, 0.0),
        glam::Vec2::new(0.0, radius.y),
        glam::Vec2::new(0.0, -radius.y),
    ]
    .into_iter()
    .filter_map(|offset| {
        let point = on_plane(projected.x + offset.x, projected.z + offset.y);
        let lifted = point + normal * 0.01;
        if transport.occluded((support + normal * 0.01).to_array(), lifted.to_array())
            || transport.occluded(eye.to_array(), lifted.to_array())
        {
            return None;
        }
        Some(eye.distance_squared(point))
    })
    .min_by(f32::total_cmp)
}

/// Distance first, then geometry as a stable tie break independent of spawn
/// order. Identical footprints are interchangeable and retain identical bytes.
#[must_use]
fn select_contact_shadows<const SLOTS: usize>(
    candidates: impl Iterator<Item = (ContactShadow, f32)>,
) -> ([Option<ContactShadow>; SLOTS], usize) {
    let mut ranked: [Option<(ContactShadow, f32)>; SLOTS] = [None; SLOTS];
    for candidate in candidates {
        let insertion = ranked.iter().position(|entry| {
            entry
                .as_ref()
                .is_none_or(|current| contact_order(&candidate, current).is_lt())
        });
        if let Some(tail) = insertion.and_then(|index| ranked.get_mut(index..)) {
            tail.rotate_right(1);
            if let Some(first) = tail.first_mut() {
                *first = Some(candidate);
            }
        }
    }
    let mut shadows = [None; SLOTS];
    let count = ranked.iter().flatten().count();
    for (slot, (shadow, _distance)) in shadows.iter_mut().zip(ranked.into_iter().flatten()) {
        *slot = Some(shadow);
    }
    (shadows, count)
}

fn contact_order(a: &(ContactShadow, f32), b: &(ContactShadow, f32)) -> std::cmp::Ordering {
    a.1.total_cmp(&b.1).then_with(|| {
        a.0.position_floor
            .iter()
            .chain(&a.0.radius_height)
            .chain(&a.0.incoming)
            .zip(
                b.0.position_floor
                    .iter()
                    .chain(&b.0.radius_height)
                    .chain(&b.0.incoming),
            )
            .map(|(left, right)| left.total_cmp(right))
            .find(|ordering| !ordering.is_eq())
            .unwrap_or(std::cmp::Ordering::Equal)
    })
}

#[cfg(test)]
#[path = "../tests/contact_shadow.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/lighting_receivers.rs"]
mod receiver_tests;
