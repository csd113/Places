//! A climb volume controls movement, but a ladder model can sit off-centre
//! inside it. Resolve its fixed contact surfaces once, outside the controller.
use crate::engine::{
    level::{Ladder, Ladders, LevelDef, LevelSurfaces, PropDef},
    physics::{PrimitiveShapeDef, ShapeDef},
    scene::LadderGrip,
};
use glam::Vec3;

pub(in crate::game) fn grips(level: &LevelDef, ladders: &Ladders) -> Vec<LadderGrip> {
    if ladders.is_empty() {
        return Vec::new();
    }
    let surfaces = LevelSurfaces::new(level);
    let models: Vec<_> = level
        .props
        .iter()
        .filter_map(|prop| frame(prop, &surfaces))
        .collect();
    (0..ladders.len())
        .filter_map(|index| ladders.get(index))
        .map(|ladder| resolve(ladder, &models))
        .collect()
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "finite authored ladder and fixed-shape dimensions in metres"
)]
fn resolve(ladder: &Ladder, models: &[(LadderGrip, f32)]) -> LadderGrip {
    let (x, z) = ladder.center();
    let forward = Vec3::new(ladder.facing_x, 0.0, ladder.facing_z);
    let center = Vec3::new(x, ladder.bottom_y, z);
    let across = Vec3::Y.cross(forward);
    let width =
        (ladder.x1 - ladder.x0).mul_add(across.x.abs(), (ladder.z1 - ladder.z0) * across.z.abs());
    // Without physical rungs, distribute the grips within the authored area.
    let mut grip = LadderGrip {
        forward,
        step: center - forward * 0.06,
        pitch: 0.33,
        last: ladder.top_y - 0.16,
        rails: center.with_y(ladder.top_y + 0.48),
        half_width: (width * 0.4).min(0.32),
    };
    if let Some(&(model, depth)) = models
        .iter()
        .filter(|(m, _)| {
            m.forward.dot(forward).abs() > 0.995
                && ladder.overlaps_disc(m.rails.x, m.rails.z, 0.01)
                && m.last > ladder.bottom_y
                && m.step.y < ladder.top_y
        })
        .min_by(|(a, _), (b, _)| {
            a.step
                .distance_squared(center)
                .total_cmp(&b.step.distance_squared(center))
        })
    {
        grip = model;
        // The approach side determines which edge the fingers curl over.
        grip.forward = forward;
        grip.step -= forward * depth;
    }
    grip
}

/// A pair of parallel upright cylinders with evenly spaced horizontal treads.
/// Reject unrelated or irregular compound shapes. No model or map IDs.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "uniform scale and local metres of validated fixed compound parts"
)]
fn frame(prop: &PropDef, surfaces: &LevelSurfaces<'_>) -> Option<(LadderGrip, f32)> {
    if !prop.has_fixed_physics_shape() || prop.span.is_some() {
        return None;
    }
    let ShapeDef::Compound { parts } = prop.physics.as_ref()?.shape.as_ref()? else {
        return None;
    };
    let upright = |side: f32| {
        parts
            .iter()
            .filter_map(|part| {
                let PrimitiveShapeDef::Cylinder {
                    half_height,
                    radius,
                } = part.shape
                else {
                    return None;
                };
                (part.offset[0] * side > 0.0 && half_height > radius * 5.0)
                    .then_some((Vec3::from(part.offset), half_height))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
    };
    let (left, height) = upright(-1.0)?;
    let (right, other) = upright(1.0)?;
    let span = (right.x - left.x) * 0.5;
    if (left.z - right.z).abs() > 0.01
        || (left.y - right.y).abs() > 0.01
        || (height - other).abs() > 0.01
        || (prop.orientation() * Vec3::Y).y < 0.999
    {
        return None;
    }
    let treads = parts.iter().filter_map(|part| {
        let PrimitiveShapeDef::Cuboid {
            half_extents: [x, y, z],
        } = part.shape
        else {
            return None;
        };
        ((x - span).abs() < span * 0.25 && y < z && z < x).then_some((Vec3::from(part.offset), z))
    });
    let (first, depth) = treads.clone().min_by(|a, b| a.0.y.total_cmp(&b.0.y))?;
    let (last, _) = treads.clone().max_by(|a, b| a.0.y.total_cmp(&b.0.y))?;
    let count = u16::try_from(treads.clone().count()).ok()?.checked_sub(1)?;
    if count == 0 {
        return None;
    }
    let pitch = (last.y - first.y) / f32::from(count);
    if !(0.15..=0.6).contains(&(pitch * prop.scale))
        || (first.x - f32::midpoint(left.x, right.x)).abs() > 0.01
        || (first.z - left.z).abs() > depth
        || first.y < left.y - height
        || last.y > left.y + height
        || !(0..=count).all(|index| {
            let expected = first + Vec3::Y * (f32::from(index) * pitch);
            treads
                .clone()
                .any(|(p, d)| p.distance(expected) < 0.005 && (d - depth).abs() < 0.005)
        })
    {
        return None;
    }
    let placement = prop.placement_matrix(surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0));
    Some((
        LadderGrip {
            forward: prop.orientation() * Vec3::Z,
            step: placement.transform_point3(first),
            pitch: pitch * prop.scale,
            last: placement.transform_point3(last).y,
            rails: placement.transform_point3((left + right) * 0.5 + Vec3::Y * height),
            half_width: span * prop.scale,
        },
        depth * prop.scale,
    ))
}
