//! Placed props, animation, floating and light control.

use crate::engine::level::{
    ActionDef, ComponentDef, EventBindingDef, LevelDef, LightDef, zombie_horde,
};
use serde::{Deserialize, Serialize};

/// Fallback prop box extents [width, height, depth] in metres, used whenever
/// neither the placed prop nor the prop catalog provides explicit sizes.
pub const PROP_FALLBACK_SIZE: [f32; 3] = [0.6, 0.9, 0.6];

/// Largest number of authored movable rigid props in one level.
///
/// This is the single movable-slot policy shared by authoring validation, the
/// loader, the item solver and the dynamic renderer. Fixed explicit collision
/// shapes have their own independent budget, and transient fragments, casings
/// and ragdolls retain their existing separate reserves.
pub const MAX_LEVEL_PHYSICS_PROPS: usize = 512;

const fn default_prop_scale() -> f32 {
    1.0
}

/// A prop occludes scene lighting unless it opts out.
const fn default_prop_occludes() -> bool {
    true
}

/// A placed prop / furniture / appliance instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PropDef {
    /// Initial live membership for individually posed actors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_active: Option<bool>,
    /// Optional benevolent guide with authored routes and one movement/pose owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feltling: Option<crate::engine::feltling::Definition>,
    /// Cosmetic opt-in; never creates or changes the guide controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feltling_costume: Option<crate::engine::props::feltling_costume::FeltlingCostume>,
    /// Explicit blind hunter capability; ordinary instances remain scenery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tall_guest: Option<crate::engine::tall_guest::Definition>,
    /// Stable per-instance id, distinct from the shared `model`/catalog id.
    ///
    /// Omitted means the deterministic default `<model short name>_<n>`, where
    /// `n` counts placements sharing that short name in array order (so the
    /// first `core:plant` is `plant_1`). An explicit id wins and must be unique
    /// across the level's whole instance-id namespace.
    #[serde(default)]
    pub id: Option<String>,
    /// Name shown by a `toggle_label` action. Omitted means the `model` id.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Registry identifier, e.g. "core:couch". Resolved through the prop catalog.
    pub model: String,
    /// Optional fitted opaque albedo texture from the catalog. Uses the canonical
    /// mannequin UV layout; rig, geometry and animations remain shared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character_texture: Option<String>,
    #[serde(default)]
    pub x: f32,
    /// Vertical offset of the prop's base above the local walkable floor (the
    /// containing room's `floor_y` plus any floor region). Negative values sink
    /// the prop into the floor (intentional). A room whose floor is at world
    /// Y `0.0` makes this the prop's absolute world Y.
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub z: f32,
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Pitch about the model's local X axis, before yaw (degrees).
    #[serde(default)]
    pub pitch_degrees: f32,
    /// Roll about the model's local Z axis, before pitch and yaw (degrees).
    #[serde(default)]
    pub roll_degrees: f32,
    #[serde(default = "default_prop_scale")]
    pub scale: f32,
    /// Static local-X module fit. The model stays upright while its rails
    /// follow the line between the two ends. Origin remains at the midpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<PropSpanDef>,
    /// Height from a Home extractor hood's underside to its chimney top, in
    /// model-local metres before the placement's ordinary uniform scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chimney_height: Option<f32>,
    /// Catalog materials replacing selected numeric glTF material slots.
    /// Original fitted UVs are retained; unmentioned slots remain unchanged.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub material_overrides: std::collections::BTreeMap<u16, String>,
    /// Add emission to selected glTF material slots while preserving their
    /// fitted artwork, alpha and surface response. Requires a fixed prop's
    /// `light` component; unmentioned slots keep their delivered emission.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub emission_overrides: std::collections::BTreeMap<u16, PropEmissionDef>,
    /// Optional named circuit shared with other fixed light owners. Members
    /// switch together and have matching authored enabled states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_group: Option<String>,
    /// Interaction toggles power for this existing fixture circuit. Flicker
    /// keeps its requested pattern while power is off; restoring power resumes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_switch: Option<String>,
    /// A wall switch available for purchases while this map runs Zombie Horde.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horde_reward: Option<zombie_horde::RewardSwitch>,
    /// Optional box extents [width, height, depth] in metres, overriding the catalog entry.
    #[serde(default)]
    pub size: Option<[f32; 3]>,
    /// Enables the static player blocker when rigid-body motion does not own the pose.
    #[serde(default)]
    pub solid: bool,
    /// Hide the model from every colour/reflection/emission pass while retaining
    /// its posed mesh in the flashlight shadow pass. Collision and interaction
    /// remain independent. Unsupported or over-budget models fail closed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shadow_only: bool,
    /// A reversible rigid clip with individually posed solid node boxes.
    /// Mutually exclusive with the fixed prop box and rigid item physics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animated_door: Option<AnimatedDoorDef>,
    /// Explicitly install the physical tread lane on a compatible placed rig.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalator: Option<crate::engine::escalator::Definition>,
    /// Fixed electrical cabinet with an independently hinged door and switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub electrical_panel: Option<crate::engine::electrical_panel::Definition>,
    /// Opt-in rigid-body settings. Omitted keeps the legacy static placement,
    /// even if the catalog declares a developer-spawned item profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physics: Option<crate::engine::physics::config::PhysicsDef>,
    /// Include this placement in shadow and light visibility tests. Disabling
    /// occlusion leaves its renderable surfaces and collision unchanged.
    #[serde(default = "default_prop_occludes")]
    pub occludes: bool,
    /// Typed components this instance carries — `interactable`, `animation`,
    /// `light`, `state`, `audio`, and so on. Omitted means the prop is scenery
    /// and carries no capabilities.
    #[serde(default)]
    pub components: Vec<ComponentDef>,
    /// What this instance's events do. See [`EventBindingDef`].
    #[serde(default)]
    pub bindings: Vec<EventBindingDef>,
    /// Generic light sources this object owns, positioned in its local frame.
    ///
    /// Zero by default: an object glows only through its material unless a
    /// light is authored here. Nothing about the object's model, material or
    /// category decides whether it lights a room.
    #[serde(default)]
    pub lights: Vec<LightDef>,
    /// Bounded, water-driven motion for a prop that floats (a pool toy, a
    /// buoy). Omitted means the prop stands where it was placed.
    #[serde(default)]
    pub float: Option<PropFloatDef>,
}

/// Shared clip-driven mechanism. Boxes are expressed in their named node's
/// local frame, including separate fixed frame stock and moving hardware.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnimatedDoorDef {
    pub clip: String,
    pub boxes: Vec<AnimatedDoorBox>,
    #[serde(default)]
    pub initial_open: bool,
    /// Gameplay lock: opening is refused, but closing remains allowed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

/// An upright oriented solid following one actual rigid animation node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnimatedDoorBox {
    pub node: String,
    pub center: [f32; 3],
    pub size: [f32; 3],
    /// Opt out of the floor approximation for hardware already represented by
    /// a leaf's contact, or mounted stock. Collision is unaffected.
    #[serde(default = "default_prop_occludes")]
    pub grounding: bool,
}

impl AnimatedDoorBox {
    pub(crate) const MAX_LOCAL_M: f32 = 32.0;

    pub(crate) const fn allows_center(value: f32) -> bool {
        value.abs() <= Self::MAX_LOCAL_M
    }

    pub(crate) const fn allows_size(value: f32) -> bool {
        value > 0.0 && value <= Self::MAX_LOCAL_M
    }
}

/// Offline fit of a centred, floor-reference, local-X static model module.
///
/// `length` and `rise` describe the span before the placement's uniform scale.
/// The negative-X end is the start; `rise` is the positive-X end's height minus
/// the start's. The Y shear retains upright supports instead of pitching them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PropSpanDef {
    /// Authored model contact length along local X, in metres.
    pub source_length: f32,
    /// Desired horizontal contact length along local X, in metres.
    pub length: f32,
    /// Signed height change from negative X to positive X, in metres.
    #[serde(default)]
    pub rise: f32,
}

/// Largest world-space span accepted for one module. Collision subdivision is
/// bounded to 128 slices at the maximum length.
pub const MAX_PROP_SPAN_LENGTH_M: f32 = 32.0;
/// Maximum width of each continuous collision slice along a span.
pub const PROP_SPAN_COLLISION_STEP_M: f32 = 0.25;

/// Bounded, water-driven motion of a floating prop.
///
/// The prop follows the water surface at its authored `(x, z)` with no
/// horizontal drift; `bob` and `heel` are authored amplitudes, never
/// accumulated deltas, and the level validator proves the whole swept
/// footprint stays inside one water volume, so the hull can never touch the
/// rim. State is per instance: each placed float owns its own phase.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PropFloatDef {
    /// Metres of hull below the waterline at rest. Required, `> 0`.
    #[serde(default)]
    pub draft: f32,
    /// Peak vertical displacement above/below the calm waterline, metres.
    #[serde(default)]
    pub bob: f32,
    /// Bob period, seconds; defaults to [`DEFAULT_FLOAT_PERIOD_S`].
    #[serde(default = "default_float_period")]
    pub bob_seconds: f32,
    /// Peak roll about the model's forward axis, degrees.
    #[serde(default)]
    pub heel_degrees: f32,
    /// Heel period, seconds; defaults to [`DEFAULT_FLOAT_PERIOD_S`].
    #[serde(default = "default_float_period")]
    pub heel_seconds: f32,
    /// Phase offset in `0..=1`. Omitted uses a deterministic golden-ratio
    /// phase per placement, so two floats never bob in lockstep.
    #[serde(default)]
    pub phase: Option<f32>,
}

/// Default period of a float's authored bob and heel, in seconds.
pub const DEFAULT_FLOAT_PERIOD_S: f32 = 2.4;

/// Largest heel a floating prop may author, in degrees.
pub const MAX_FLOAT_HEEL_DEGREES: f32 = 45.0;

/// Largest number of floating props one level may declare.
pub const MAX_LEVEL_FLOAT_PROPS: usize = 32;

const fn default_float_period() -> f32 {
    DEFAULT_FLOAT_PERIOD_S
}

/// Explicit emission for one fitted model material slot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PropEmissionDef {
    /// Linear emissive colour, each channel in 0..=1.
    pub color: [f32; 3],
    /// Finite nonnegative strength, at most eight.
    pub intensity: f32,
}

/// Shared authored state for a fixed prop's light sources and luminous slots.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PropLightControl {
    pub enabled: bool,
    pub switchable: bool,
    pub emission_scale: f32,
}

impl LevelDef {
    /// Fitted textures are independent of model identity and require explicit host support.
    #[must_use]
    pub fn has_character_textures(&self) -> bool {
        self.props
            .iter()
            .any(|prop| prop.character_texture.is_some())
            || self
                .spawn_templates
                .iter()
                .any(|template| template.character_texture.is_some())
    }

    fn authored_actions(&self) -> impl Iterator<Item = &ActionDef> {
        self.all_bindings()
            .into_iter()
            .flatten()
            .flat_map(|binding| &binding.actions)
            .chain(
                self.sequences
                    .iter()
                    .flat_map(|sequence| &sequence.steps)
                    .flat_map(crate::engine::entities::sequences::SequenceStepDef::actions),
            )
    }

    /// Script calls may be indirect, so every scripted member needs the host API.
    pub(crate) fn uses_actor_lifecycle(&self) -> bool {
        !self.script_sources.is_empty()
            || self.props.iter().any(|prop| !prop.starts_active())
            || self
                .routes
                .iter()
                .any(|route| self.spawn_points.iter().any(|point| point.id == route.id))
            || self.authored_actions().any(|action| {
                matches!(
                    action.kind(),
                    "set_active" | "actor_route" | "reset_scope" | "despawn_entity"
                )
            })
    }

    /// True when any binding or sequence requests miniature lane physics.
    #[must_use]
    pub fn has_mannequin_pins(&self) -> bool {
        self.authored_actions()
            .any(|action| action.kind() == "mannequin_pins")
    }

    /// True when source semantics require hidden models with real flashlight shadows.
    #[must_use]
    pub fn has_shadow_only_entities(&self) -> bool {
        self.props.iter().any(|prop| prop.shadow_only)
            || self
                .spawn_templates
                .iter()
                .any(|template| template.shadow_only)
    }
}

impl PropDef {
    pub(crate) fn starts_active(&self) -> bool {
        self.start_active.unwrap_or(true)
    }

    /// Static geometry and dedicated mechanisms have different lifetime owners.
    pub(crate) fn supports_lifecycle(&self) -> bool {
        !self.solid
            && self.physics.is_none()
            && self.float.is_none()
            && self.tall_guest.is_none()
            && self.feltling.is_none()
            && self.animated_door.is_none()
            && self.escalator.is_none()
            && self.electrical_panel.is_none()
            && self.light_control().is_none()
            && self.lights.is_empty()
            && self.span.is_none()
            && !self.components.iter().any(|component| {
                matches!(
                    component,
                    ComponentDef::NavObstacle {
                        size: _,
                        affects_nav: _
                    } | ComponentDef::Carry(_)
                )
            })
            && crate::engine::assets::AssetCatalog::installed()
                .placeable(&self.model)
                .is_some_and(|entry| entry.entity_type.is_some())
    }

    /// Stable controller identity after the level's fixture controls.
    pub(crate) fn light_control_index(
        &self,
        fixture_count: usize,
        prop_index: usize,
    ) -> Option<u32> {
        self.light_control()
            .and_then(|_| u32::try_from(fixture_count.checked_add(prop_index)?).ok())
    }

    /// A fixed prop's optional owner-wide light and emission state.
    #[must_use]
    pub fn light_control(&self) -> Option<PropLightControl> {
        self.components.iter().find_map(|component| {
            if let ComponentDef::Light {
                enabled,
                switchable,
                emission_scale,
            } = component
            {
                Some(PropLightControl {
                    enabled: *enabled,
                    switchable: *switchable,
                    emission_scale: *emission_scale,
                })
            } else {
                None
            }
        })
    }

    /// Shared placement transform for rendering, occlusion and tooling.
    #[must_use]
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "finite validated float matrix math"
    )]
    pub fn placement_matrix(&self, base_y: f32) -> glam::Mat4 {
        let fit = self.span.map_or(glam::Mat4::IDENTITY, |span| {
            glam::Mat4::from_cols(
                glam::Vec4::new(
                    span.length / span.source_length,
                    span.rise / span.source_length,
                    0.0,
                    0.0,
                ),
                glam::Vec4::Y,
                glam::Vec4::Z,
                glam::Vec4::W,
            )
        });
        glam::Mat4::from_translation(glam::Vec3::new(self.x, base_y + self.y, self.z))
            * glam::Mat4::from_quat(self.orientation())
            * glam::Mat4::from_scale(glam::Vec3::splat(self.scale))
            * fit
    }

    /// Authored rotation, applied as roll, then pitch, then world yaw.
    #[must_use]
    pub fn orientation(&self) -> glam::Quat {
        glam::Quat::from_euler(
            glam::EulerRot::YXZ,
            self.rotation_degrees.to_radians(),
            self.pitch_degrees.to_radians(),
            self.roll_degrees.to_radians(),
        )
    }

    /// Shared conservative transformed envelope for collision, selection and
    /// gameplay targeting. `size` describes unscaled model-origin dimensions;
    /// the local base is Y=0, with X/Z centred, exactly as catalog prop boxes.
    #[must_use]
    pub fn placement_bounds(&self, base_y: f32, size: [f32; 3]) -> crate::engine::spatial::Aabb {
        let transform = self.placement_matrix(base_y);
        if self.electrical_panel.is_some() {
            return crate::engine::electrical_panel::body_bounds(transform);
        }
        let mut bounds = crate::engine::spatial::Aabb::EMPTY;
        for x in [-size[0] * 0.5, size[0] * 0.5] {
            for y in [0.0, size[1]] {
                for z in [-size[2] * 0.5, size[2] * 0.5] {
                    bounds.expand(
                        transform
                            .transform_point3(glam::Vec3::new(x, y, z))
                            .to_array(),
                    );
                }
            }
        }
        if let Some(duct) = crate::engine::props::extractor_hood::duct(self) {
            bounds = bounds.union(&duct.bounds(transform));
        }
        bounds
    }

    /// Explicit immutable rigid collision; the player's legacy standable box
    /// remains independent to preserve controller behavior.
    #[must_use]
    pub fn has_fixed_physics_shape(&self) -> bool {
        self.physics.as_ref().is_some_and(|def| {
            def.motion == crate::engine::physics::BodyMotion::Fixed && def.shape.is_some()
        })
    }
    /// Whether physics owns the pose instead of immutable placement geometry.
    #[must_use]
    pub const fn is_physics_movable(&self) -> bool {
        match self.physics.as_ref() {
            Some(physics) => physics.motion.is_movable(),
            None => false,
        }
    }

    /// Box extents in metres, applying `scale` to the explicit `size` when
    /// present or to `fallback` otherwise.
    #[must_use]
    pub fn resolved_size(&self, fallback: [f32; 3]) -> [f32; 3] {
        let base = self.size.unwrap_or(fallback);
        let (width_scale, shear_height) = self.span.map_or((1.0, 0.0), |span| {
            (
                span.length / span.source_length,
                span.rise.abs() * base[0] / span.source_length,
            )
        });
        [
            base[0] * width_scale * self.scale,
            (base[1] + shear_height) * self.scale,
            base[2] * self.scale,
        ]
    }
}
