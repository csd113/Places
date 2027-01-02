//! Model-space collider editing. Standalone primitives use the measured centre,
//! whereas each compound part carries its own model-origin offset.

use glam::Vec3;

use super::{Draft, Page};
use crate::engine::physics::config::{MAX_COMPOUND_PARTS, MAX_HULL_POINTS};
use crate::engine::physics::{CompoundPart, PrimitiveShapeDef, ShapeDef};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Shape {
    Automatic,
    Installed,
    Box,
    Sphere,
    Cylinder,
    Hull,
    Compound,
}

#[derive(Clone, Copy)]
pub(super) enum Primitive<'a> {
    Box([f32; 3]),
    Sphere(f32),
    Cylinder(f32, f32),
    Hull(&'a [[f32; 3]]),
}

impl<'a> From<&'a PrimitiveShapeDef> for Primitive<'a> {
    fn from(shape: &'a PrimitiveShapeDef) -> Self {
        match shape {
            PrimitiveShapeDef::Cuboid { half_extents } => Self::Box(*half_extents),
            PrimitiveShapeDef::Sphere { radius } => Self::Sphere(*radius),
            PrimitiveShapeDef::Cylinder {
                half_height,
                radius,
            } => Self::Cylinder(*half_height, *radius),
            PrimitiveShapeDef::ConvexHull { points } => Self::Hull(points),
        }
    }
}

impl Primitive<'_> {
    pub(super) const fn kind(self) -> Shape {
        match self {
            Self::Box(_) => Shape::Box,
            Self::Sphere(_) => Shape::Sphere,
            Self::Cylinder(_, _) => Shape::Cylinder,
            Self::Hull(_) => Shape::Hull,
        }
    }
}

impl Draft {
    pub(super) fn parts(&self) -> Result<&[CompoundPart], String> {
        match self.body()?.shape.as_ref() {
            Some(ShapeDef::Compound { parts }) => Ok(parts),
            _ => Err("Choose a compound shape first".into()),
        }
    }

    fn parts_mut(&mut self) -> Result<&mut Vec<CompoundPart>, String> {
        match self.body_mut()?.shape.as_mut() {
            Some(ShapeDef::Compound { parts }) => Ok(parts),
            _ => Err("Choose a compound shape first".into()),
        }
    }

    pub(super) fn part(&self) -> Result<&CompoundPart, String> {
        self.parts()?
            .get(self.part)
            .ok_or_else(|| "Select a compound part".into())
    }

    pub(super) fn part_mut(&mut self) -> Result<&mut CompoundPart, String> {
        let index = self.part;
        self.parts_mut()?
            .get_mut(index)
            .ok_or_else(|| "Select a compound part".into())
    }

    pub(super) fn primitive(&self) -> Result<Primitive<'_>, String> {
        match self.body()?.shape.as_ref() {
            Some(ShapeDef::Cuboid { half_extents }) => Ok(Primitive::Box(*half_extents)),
            Some(ShapeDef::Sphere { radius }) => Ok(Primitive::Sphere(*radius)),
            Some(ShapeDef::Cylinder {
                half_height,
                radius,
            }) => Ok(Primitive::Cylinder(*half_height, *radius)),
            Some(ShapeDef::ConvexHull { points }) => Ok(Primitive::Hull(points)),
            Some(ShapeDef::Compound { parts: _ }) => Ok(Primitive::from(&self.part()?.shape)),
            None => Err("Choose an explicit shape first".into()),
        }
    }

    pub(super) fn points(&self) -> Result<&[[f32; 3]], String> {
        if let Primitive::Hull(points) = self.primitive()? {
            Ok(points)
        } else {
            Err("Choose a convex hull first".into())
        }
    }

    pub(super) fn points_mut(&mut self) -> Result<&mut Vec<[f32; 3]>, String> {
        let index = self.part;
        match self.body_mut()?.shape.as_mut() {
            Some(ShapeDef::ConvexHull { points }) => return Ok(points),
            Some(ShapeDef::Compound { parts }) => {
                if let Some(CompoundPart {
                    shape: PrimitiveShapeDef::ConvexHull { points },
                    offset: _,
                }) = parts.get_mut(index)
                {
                    return Ok(points);
                }
            }
            Some(
                ShapeDef::Cuboid { half_extents: _ }
                | ShapeDef::Sphere { radius: _ }
                | ShapeDef::Cylinder {
                    half_height: _,
                    radius: _,
                },
            )
            | None => {}
        }
        Err("Choose a convex hull first".into())
    }

    pub(super) fn half_mut(&mut self) -> Result<&mut [f32; 3], String> {
        let index = self.part;
        if let Some(shape) = self.body_mut()?.shape.as_mut() {
            if let ShapeDef::Cuboid { half_extents } = shape {
                return Ok(half_extents);
            }
            if let ShapeDef::Compound { parts } = shape
                && let Some(CompoundPart {
                    shape: PrimitiveShapeDef::Cuboid { half_extents },
                    offset: _,
                }) = parts.get_mut(index)
            {
                return Ok(half_extents);
            }
        }
        Err("Choose a box first".into())
    }

    pub(super) fn radius_mut(&mut self, height: bool) -> Result<&mut f32, String> {
        let index = self.part;
        match self.body_mut()?.shape.as_mut() {
            Some(ShapeDef::Sphere { radius }) if !height => return Ok(radius),
            Some(ShapeDef::Cylinder {
                half_height,
                radius,
            }) => return Ok(if height { half_height } else { radius }),
            Some(ShapeDef::Compound { parts }) => {
                if let Some(part) = parts.get_mut(index) {
                    match &mut part.shape {
                        PrimitiveShapeDef::Sphere { radius } if !height => return Ok(radius),
                        PrimitiveShapeDef::Cylinder {
                            half_height,
                            radius,
                        } => {
                            return Ok(if height { half_height } else { radius });
                        }
                        PrimitiveShapeDef::Sphere { radius: _ }
                        | PrimitiveShapeDef::Cuboid { half_extents: _ }
                        | PrimitiveShapeDef::ConvexHull { points: _ } => {}
                    }
                }
            }
            Some(
                ShapeDef::Sphere { radius: _ }
                | ShapeDef::Cuboid { half_extents: _ }
                | ShapeDef::ConvexHull { points: _ },
            )
            | None => {}
        }
        Err("Choose a sphere or cylinder first".into())
    }

    /// Seed a bounded envelope with actual support vertices from the installed
    /// mesh. Editing a part uses its local frame, never a cached world transform.
    fn fitted_hull(&self, origin: Vec3) -> Result<Vec<[f32; 3]>, String> {
        let asset = self
            .model
            .asset
            .as_deref()
            .ok_or("This model has not loaded yet")?;
        let mut result = Vec::with_capacity(26);
        for x in [-1.0_f32, 0.0, 1.0] {
            for y in [-1.0_f32, 0.0, 1.0] {
                for z in [-1.0_f32, 0.0, 1.0] {
                    let direction = Vec3::new(x, y, z);
                    if direction == Vec3::ZERO {
                        continue;
                    }
                    let support = asset
                        .model
                        .vertices
                        .iter()
                        .map(|vertex| Vec3::from_array(vertex.pos))
                        .max_by(|a, b| a.dot(direction).total_cmp(&b.dot(direction)))
                        .ok_or("This model has no contact vertices")?;
                    let local = [
                        support.x - origin.x,
                        support.y - origin.y,
                        support.z - origin.z,
                    ];
                    if !result.contains(&local) {
                        result.push(local);
                    }
                }
            }
        }
        let hull = ShapeDef::ConvexHull { points: result };
        hull.validate_scale(self.model.scale)?;
        if let ShapeDef::ConvexHull { points } = hull {
            Ok(points)
        } else {
            Err("Could not fit a convex hull".into())
        }
    }

    pub(super) fn set_shape(&mut self, target: Shape) -> Result<(), String> {
        if target == Shape::Compound && self.parts().is_ok() {
            self.page = Page::Part;
            return Ok(());
        }
        let bounds = self.model.bounds()?;
        let half = bounds.half();
        let shape = match target {
            Shape::Automatic => None,
            Shape::Installed => Some(
                self.model
                    .installed
                    .clone()
                    .ok_or("No installed shape for this model")?,
            ),
            Shape::Box => Some(ShapeDef::Cuboid {
                half_extents: half.to_array(),
            }),
            Shape::Sphere => Some(ShapeDef::Sphere {
                radius: half.max_element(),
            }),
            Shape::Cylinder => Some(ShapeDef::Cylinder {
                half_height: half.y,
                radius: half.x.max(half.z),
            }),
            Shape::Hull => Some(ShapeDef::ConvexHull {
                points: self.fitted_hull(bounds.center())?,
            }),
            Shape::Compound => {
                let center = bounds.center();
                let primitive = self.primitive().map_or_else(
                    |_| PrimitiveShapeDef::Cuboid {
                        half_extents: half.to_array(),
                    },
                    |part| match part {
                        Primitive::Box(half_extents) => PrimitiveShapeDef::Cuboid { half_extents },
                        Primitive::Sphere(radius) => PrimitiveShapeDef::Sphere { radius },
                        Primitive::Cylinder(half_height, radius) => PrimitiveShapeDef::Cylinder {
                            half_height,
                            radius,
                        },
                        Primitive::Hull(points) => PrimitiveShapeDef::ConvexHull {
                            points: points.to_vec(),
                        },
                    },
                );
                Some(ShapeDef::Compound {
                    parts: vec![CompoundPart {
                        offset: center.to_array(),
                        shape: primitive,
                    }],
                })
            }
        };
        self.body_mut()?.shape = shape;
        self.part = 0;
        self.point = 0;
        if self.parts().is_ok() {
            self.page = Page::Part;
        }
        Ok(())
    }

    pub(super) fn set_primitive(&mut self, shape: Shape) -> Result<(), String> {
        let half = self.model.bounds()?.half();
        self.part_mut()?.shape = match shape {
            Shape::Box => PrimitiveShapeDef::Cuboid {
                half_extents: half.to_array(),
            },
            Shape::Sphere => PrimitiveShapeDef::Sphere {
                radius: half.max_element(),
            },
            Shape::Cylinder => PrimitiveShapeDef::Cylinder {
                half_height: half.y,
                radius: half.x.max(half.z),
            },
            Shape::Hull => PrimitiveShapeDef::ConvexHull {
                points: self.fitted_hull(Vec3::from_array(self.part()?.offset))?,
            },
            Shape::Automatic | Shape::Installed | Shape::Compound => {
                return Err("A part needs one primitive".into());
            }
        };
        self.point = 0;
        Ok(())
    }

    pub(super) fn add_part(&mut self) -> Result<(), String> {
        let bounds = self.model.bounds()?;
        let parts = self.parts_mut()?;
        if parts.len() >= MAX_COMPOUND_PARTS {
            return Err(format!("The limit is {MAX_COMPOUND_PARTS} parts"));
        }
        let next = parts.len();
        parts.push(CompoundPart {
            offset: bounds.center().to_array(),
            shape: PrimitiveShapeDef::Cuboid {
                half_extents: bounds.half().to_array().map(|half| half * 0.5),
            },
        });
        self.part = next;
        self.point = 0;
        Ok(())
    }

    pub(super) fn remove_part(&mut self) -> Result<(), String> {
        let index = self.part;
        let parts = self.parts_mut()?;
        if parts.len() < 2 || index >= parts.len() {
            return Err("A compound requires at least one part".into());
        }
        let _removed = parts.remove(index);
        self.part = index.min(parts.len().saturating_sub(1));
        self.point = 0;
        Ok(())
    }

    pub(super) fn add_point(&mut self) -> Result<(), String> {
        let points = self.points_mut()?;
        if points.len() >= MAX_HULL_POINTS {
            return Err(format!("The limit is {MAX_HULL_POINTS} hull points"));
        }
        let next = points.len();
        points.push([0.0; 3]);
        self.point = next;
        Ok(())
    }

    pub(super) fn remove_point(&mut self) -> Result<(), String> {
        let index = self.point;
        let points = self.points_mut()?;
        if points.len() <= 4 || index >= points.len() {
            return Err("A hull needs at least four non-coplanar points".into());
        }
        let _removed = points.remove(index);
        self.point = index.min(points.len().saturating_sub(1));
        Ok(())
    }
}
