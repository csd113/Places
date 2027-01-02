//! Catalog ownership, movement policy and reversible profile changes.

use std::sync::Arc;

use glam::Vec3;

use super::{Draft, Flag, List};
use crate::editor::document::Document;
use crate::editor::document::physics_placement::{Source, placement_profile};
use crate::engine::assets::AssetCatalog;
use crate::engine::level::{
    ComponentDef, DEFAULT_FLOAT_PERIOD_S, LightDef, LightShapeKind, MAX_PROP_LIGHTS,
    MAX_PROP_MATERIALS, PropDef, PropEmissionDef, PropFloatDef, PropSpanDef,
};
use crate::engine::lighting::LightFalloff;
use crate::engine::physics::{BodyMotion, ItemWorld, PhysicsDef, ShapeDef};
use crate::engine::props::{LoadedPropAsset, extractor_hood, rigid_asset_bounds};

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub min: Vec3,
    pub max: Vec3,
}

impl Bounds {
    pub(super) fn center(self) -> Vec3 {
        self.max.midpoint(self.min)
    }

    pub(super) fn half(self) -> Vec3 {
        self.dimensions().map(|length| length * 0.5).into()
    }

    pub(super) fn dimensions(self) -> [f32; 3] {
        [
            self.max.x - self.min.x,
            self.max.y - self.min.y,
            self.max.z - self.min.z,
        ]
    }
}

pub(super) struct Model {
    pub id: String,
    pub asset: Option<Arc<LoadedPropAsset>>,
    pub size: Option<[f32; 3]>,
    pub scale: f32,
    pub slots: usize,
    pub fit: Result<Bounds, String>,
    pub installed: Option<ShapeDef>,
    pub moving: Result<PhysicsDef, String>,
    pub fixed_error: Option<&'static str>,
    pub static_only: bool,
    pub light_control: bool,
}

impl Model {
    pub(super) fn load(app: &super::App, prop: &PropDef) -> Self {
        let catalog = &app.catalog;
        let entry = catalog.placeable(&prop.model);
        let asset = entry
            .and_then(|record| record.model.as_deref())
            .and_then(|file| app.viewport.resident_model(file));
        let fit = asset.as_deref()
            .ok_or_else(|| "This model is unavailable in the current preview. Show it and reopen after the scene loads.".to_owned())
            .and_then(rigid_asset_bounds)
            .map(|(min,max)| Bounds { min: Vec3::from_array(min), max: Vec3::from_array(max) });
        let slots = asset
            .as_deref()
            .map_or(0, |loaded| loaded.model.materials.min(MAX_PROP_MATERIALS));
        let installed = entry.and_then(|record| {
            [
                record.editor_placement_physics.as_ref(),
                record.physics.as_ref(),
            ]
            .into_iter()
            .flatten()
            .find_map(|def| def.shape.clone())
        });
        let fixed_error = if prop.shadow_only {
            Some("Disable Shadow only first. The shadow caster cannot own a body.")
        } else if prop.animated_door.is_some()
            || prop.electrical_panel.is_some()
            || prop.escalator.is_some()
        {
            Some("A mechanism already owns movement and contacts for this prop.")
        } else if prop.model == extractor_hood::MODEL {
            Some("The extractor hood requires non-solid scenery.")
        } else if prop.feltling.is_some() || prop.tall_guest.is_some() {
            Some("The actor controller owns this model's pose.")
        } else {
            None
        };
        let moving = if !prop.bindings.is_empty()
            || prop.components.iter().any(|component| {
                !matches!(
                    component,
                    ComponentDef::Audio {
                        sound: _,
                        gain: _,
                        looped: _,
                        enabled: _,
                        playing: _,
                        time_domain: _,
                    }
                )
            }) {
            Err("Movable props accept audio only. Review components and bindings first.".into())
        } else {
            placement_profile(catalog, &prop.model)
        };
        Self {
            id: prop.model.clone(),
            asset,
            size: entry.and_then(|record| record.size),
            scale: prop.scale,
            slots,
            fit,
            installed,
            moving,
            fixed_error,
            static_only: prop.components.is_empty()
                && prop.bindings.is_empty()
                && !prop.shadow_only,
            light_control: prop.light_control().is_some(),
        }
    }

    pub(super) fn bounds(&self) -> Result<Bounds, String> {
        self.fit.clone()
    }

    /// Exercise the same bounded collision and mass-property construction used
    /// for an authored body, including installed ballast and scaled displacement.
    pub(super) fn check_physics(
        &self,
        catalog: &AssetCatalog,
        prop: &PropDef,
    ) -> Result<(), String> {
        let Some(authored) = prop.physics.as_ref() else {
            return Ok(());
        };
        let effective = catalog.fitted_pickup_physics(&prop.model, authored);
        if effective.motion == BodyMotion::Fixed && effective.shape.is_none() {
            return Ok(());
        }
        let bounds = self.bounds()?;
        let mut world = ItemWorld::default();
        // The rigid solver's mass and shape checks are translation invariant.
        let extent = (bounds.min, bounds.max);
        if effective.motion.is_movable() {
            world.spawn_authored_oriented(
                1,
                &effective,
                extent,
                Vec3::ZERO,
                prop.orientation(),
                prop.scale,
            )
        } else {
            world.install_fixed_shape_oriented(
                &effective,
                extent,
                Vec3::ZERO,
                prop.orientation(),
                prop.scale,
            )
        }
    }
}

impl Draft {
    pub(super) const fn body(&self) -> Result<&PhysicsDef, &'static str> {
        match self.properties.physics.as_ref() {
            Some(body) => Ok(body),
            None => Err("Choose Fixed, Dynamic or Kinematic on the Body page first"),
        }
    }

    pub(super) fn body_mut(&mut self) -> Result<&mut PhysicsDef, String> {
        self.properties
            .physics
            .as_mut()
            .ok_or_else(|| "Choose a body first".into())
    }

    pub(super) fn unavailable(&self, motion: BodyMotion) -> Option<&str> {
        let p = &self.properties;
        self.model
            .fixed_error
            .or_else(|| self.model.fit.as_ref().err().map(String::as_str))
            .or_else(|| {
                if p.float.is_some() {
                    Some("Disable surface float first. It owns the pose.")
                } else if p.span.is_some()
                    || !p.material_overrides.is_empty()
                    || p.character_texture.is_some()
                {
                    Some("Clear span, fitted materials or skin first. They require static scenery.")
                } else if motion.is_movable() && !p.lights.is_empty() {
                    Some("Attached sources need a fixed owner. Remove the sources first.")
                } else if motion.is_movable() {
                    self.model.moving.as_ref().err().map(String::as_str)
                } else {
                    None
                }
            })
    }

    pub(super) fn motion(
        &mut self,
        requested: Option<BodyMotion>,
        document: &Document,
    ) -> Result<(), String> {
        if requested == self.properties.physics.as_ref().map(|body| body.motion) {
            return Ok(());
        }
        let Some(motion) = requested else {
            self.suspended = self.properties.physics.take();
            self.properties.editor_locked_pickup = None;
            return Ok(());
        };
        if let Some(reason) = self.unavailable(motion) {
            return Err(reason.to_owned());
        }
        let mut body = self
            .properties
            .physics
            .as_ref()
            .or(self.suspended.as_ref())
            .or_else(|| self.model.moving.as_ref().ok())
            .cloned()
            .unwrap_or_default();
        let pickup_allowed = self
            .model
            .moving
            .as_ref()
            .is_ok_and(|profile| profile.pickup);
        let deferred = self
            .suspended
            .as_ref()
            .filter(|saved| saved.motion == BodyMotion::Dynamic);
        let allow_pickup = pickup_allowed
            && self
                .properties
                .editor_locked_pickup
                .unwrap_or_else(|| deferred.map_or(body.pickup, |saved| saved.pickup));
        let mut locked = None;
        if motion == BodyMotion::Fixed {
            if body.shape.is_none() {
                body.shape = Some(ShapeDef::Cuboid {
                    half_extents: self.model.bounds()?.half().to_array(),
                });
            }
            body.reset_group = None;
            locked = Some(allow_pickup);
        } else if body.reset_group.is_none() {
            body.reset_group = self
                .suspended
                .as_ref()
                .and_then(|saved| saved.reset_group.clone());
            if body.reset_group.is_none() {
                body.reset_group = Some(document.available_physics_group()?);
            }
        }
        if motion == BodyMotion::Dynamic {
            if let Some(saved) = deferred {
                body.water = saved.water;
                body.npc_only_movement = saved.npc_only_movement;
            }
            body.pickup = allow_pickup;
        } else {
            body.pickup = false;
            body.npc_only_movement = false;
            body.water = None;
        }
        body.ballast = None;
        body.motion = motion;
        if self
            .properties
            .physics
            .as_ref()
            .is_some_and(|current| current.motion == BodyMotion::Dynamic)
        {
            self.suspended = self.properties.physics.take();
        }
        self.properties.physics = Some(body);
        self.properties.editor_locked_pickup = locked;
        self.part = 0;
        self.point = 0;
        Ok(())
    }

    fn fitted_size(&self) -> Result<[f32; 3], String> {
        if let Some(size) = self.properties.size.or(self.model.size) {
            return Ok(size);
        }
        let bounds = self.model.bounds()?;
        Ok(bounds.dimensions())
    }

    pub(super) fn toggle(&mut self, flag: Flag) -> Result<(), String> {
        match flag {
            Flag::Pickup => {
                if !self.model.moving.as_ref().is_ok_and(|body| body.pickup) {
                    return Err("This installed profile disallows pickup".into());
                }
                match self.body()?.motion {
                    BodyMotion::Fixed => {
                        self.properties.editor_locked_pickup =
                            Some(!self.properties.editor_locked_pickup.unwrap_or(false));
                    }
                    BodyMotion::Dynamic => self.body_mut()?.pickup = !self.body()?.pickup,
                    BodyMotion::Kinematic => return Err("Kinematic motion owns the pose".into()),
                }
            }
            Flag::NpcOnly => self.body_mut()?.npc_only_movement = !self.body()?.npc_only_movement,
            Flag::Solid => self.properties.solid = !self.properties.solid,
            Flag::Size => {
                self.properties.size = if self.properties.size.is_some() {
                    if self.properties.span.is_some() {
                        return Err("Turn off span before clearing its contact size".into());
                    }
                    None
                } else {
                    Some(self.fitted_size()?)
                };
            }
            Flag::Drag => {
                let body = self.body_mut()?;
                body.water = body.water.is_none().then(Default::default);
            }
            Flag::Float => {
                self.properties.float = self.properties.float.is_none().then_some(PropFloatDef {
                    draft: 0.1,
                    bob: 0.0,
                    bob_seconds: DEFAULT_FLOAT_PERIOD_S,
                    heel_degrees: 0.0,
                    heel_seconds: DEFAULT_FLOAT_PERIOD_S,
                    phase: None,
                });
            }
            Flag::Span => {
                if self.properties.span.is_some() {
                    self.properties.span = None;
                } else {
                    let size = self.fitted_size()?;
                    let [source_length, _, _] = size;
                    self.properties.size = Some(size);
                    self.properties.span = Some(PropSpanDef {
                        source_length,
                        length: source_length,
                        rise: 0.0,
                    });
                }
            }
            Flag::Occludes => self.properties.occludes = !self.properties.occludes,
            Flag::Emission => {
                if self
                    .properties
                    .emission_overrides
                    .remove(&self.slot)
                    .is_none()
                {
                    let _old = self.properties.emission_overrides.insert(
                        self.slot,
                        PropEmissionDef {
                            color: [1.0; 3],
                            intensity: 1.0,
                        },
                    );
                }
            }
            Flag::LightPower => self.light_mut()?.enabled = !self.light()?.enabled,
            Flag::Caustics => {
                let light = self.light_mut()?;
                light.caustics = match light.caustics {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
            }
        }
        Ok(())
    }
}

pub(super) const fn adjacent(index: usize, len: usize, forward: bool) -> usize {
    if forward {
        if index.saturating_add(1) < len {
            index.saturating_add(1)
        } else {
            0
        }
    } else if index > 0 {
        index.saturating_sub(1)
    } else {
        len.saturating_sub(1)
    }
}

impl Draft {
    pub(super) fn light(&self) -> Result<&LightDef, String> {
        self.properties
            .lights
            .get(self.light)
            .map(|source| &source.light)
            .ok_or_else(|| "Select an attached light first".into())
    }

    pub(super) fn light_mut(&mut self) -> Result<&mut LightDef, String> {
        self.properties
            .lights
            .get_mut(self.light)
            .map(|source| &mut source.light)
            .ok_or_else(|| "Select an attached light first".into())
    }

    pub(super) fn change_light_shape(&mut self, shape: LightShapeKind) -> Result<(), String> {
        let light = self.light_mut()?;
        if light.shape != shape {
            light.half_width = (shape == LightShapeKind::Rect).then_some(0.25);
            light.half_depth = (shape == LightShapeKind::Rect).then_some(0.25);
            light.length = (shape == LightShapeKind::Line).then_some(1.0);
            light.shape = shape;
        }
        Ok(())
    }

    pub(super) fn cycle_falloff(&mut self) -> Result<(), String> {
        let light = self.light_mut()?;
        light.falloff = match light.falloff {
            None => Some(LightFalloff::Smooth),
            Some(LightFalloff::Smooth) => Some(LightFalloff::Linear),
            Some(LightFalloff::Linear) => Some(LightFalloff::Constant),
            Some(LightFalloff::Constant) => None,
        };
        Ok(())
    }

    pub(super) fn add(&mut self, list: List, document: &Document) -> Result<(), String> {
        match list {
            List::Group => self.body_mut()?.reset_group = Some(document.available_physics_group()?),
            List::Light => {
                if self.properties.lights.len() >= MAX_PROP_LIGHTS {
                    return Err(format!(
                        "A model can own at most {MAX_PROP_LIGHTS} light sources"
                    ));
                }
                self.light = self.properties.lights.len();
                self.properties.lights.push(Source {
                    original: None,
                    light: LightDef {
                        shape: LightShapeKind::Point,
                        half_width: None,
                        half_depth: None,
                        length: None,
                        offset: [0.0; 3],
                        rotation_degrees: 0.0,
                        color: None,
                        intensity: None,
                        range: None,
                        falloff: None,
                        enabled: true,
                        caustics: None,
                    },
                });
            }
            List::Part => self.add_part()?,
            List::Point => self.add_point()?,
            List::Slot | List::Material | List::Texture => {
                return Err("Choose an installed asset".into());
            }
        }
        Ok(())
    }

    pub(super) fn remove(&mut self, list: List) -> Result<(), String> {
        match list {
            List::Group => self.body_mut()?.reset_group = None,
            List::Light => {
                let _source = self.light()?;
                let _removed = self.properties.lights.remove(self.light);
                self.light = self
                    .light
                    .min(self.properties.lights.len().saturating_sub(1));
            }
            List::Material => drop(self.properties.material_overrides.remove(&self.slot)),
            List::Texture => self.properties.character_texture = None,
            List::Part => self.remove_part()?,
            List::Point => self.remove_point()?,
            List::Slot => return Err("Material slots belong to the model".into()),
        }
        Ok(())
    }

    pub(super) fn step(
        &mut self,
        list: List,
        forward: bool,
        catalog: &AssetCatalog,
        browser: &crate::editor::browser::Browser,
        document: &Document,
    ) -> Result<(), String> {
        match list {
            List::Light => self.light = adjacent(self.light, self.properties.lights.len(), forward),
            List::Slot => {
                self.slot =
                    u16::try_from(adjacent(usize::from(self.slot), self.model.slots, forward))
                        .map_err(|error| error.to_string())?;
            }
            List::Part => {
                self.part = adjacent(self.part, self.parts()?.len(), forward);
                self.point = 0;
            }
            List::Point => self.point = adjacent(self.point, self.points()?.len(), forward),
            List::Group => {
                let mut options: Vec<_> = document
                    .level()
                    .props
                    .iter()
                    .filter_map(|prop| prop.physics.as_ref()?.reset_group.as_deref())
                    .collect();
                options.sort_unstable();
                options.dedup();
                let next = cycle(&options, self.body()?.reset_group.as_deref(), forward)
                    .ok_or("No existing physics groups. Choose New or enter a name.")?;
                self.body_mut()?.reset_group = Some(next.to_owned());
            }
            List::Material | List::Texture => {
                use crate::editor::browser::ChoiceKind;
                let (kind, field) = if list == List::Material {
                    (ChoiceKind::Materials, super::Field::Material)
                } else {
                    (ChoiceKind::CharacterTextures, super::Field::Texture)
                };
                let options: Vec<_> = browser.searchable(kind).map(|(id, _)| id).collect();
                let next = cycle(&options, self.current_asset(), forward)
                    .ok_or("No matching installed assets")?;
                self.set(field, next, catalog)?;
            }
        }
        Ok(())
    }
}

fn cycle<'a>(choices: &[&'a str], current: Option<&str>, forward: bool) -> Option<&'a str> {
    let index = choices
        .iter()
        .position(|choice| Some(*choice) == current)
        .map_or_else(
            || {
                if forward {
                    0
                } else {
                    choices.len().saturating_sub(1)
                }
            },
            |i| adjacent(i, choices.len(), forward),
        );
    choices.get(index).copied()
}
