//! Dynamic objects: the moving half of the scene.
//!
//! Static geometry shares world-space buffers. Each moving object owns a
//! transform and references a reusable model-space mesh.
//!
//! ```text
//! static                              dynamic (this module)
//! ------                              ----------------------
//! authored in the level JSON          spawned by game code or movable props
//! transformed once at level load      transformed every frame (matrix only)
//! fixed geometry and transforms       model-space mesh, live transform
//! static acceleration structure       refitted bounds and local-space rays
//! ```
//!
//! Representation
//! --------------
//! [`DynamicScene`] owns a bounded, ordered list of [`DynamicObject`]s and one
//! [`DynamicMesh`] per distinct model. A mesh is the *same*
//! [`crate::engine::props::LoadedPropAsset`] the static prop path resolves, converted
//! once into render vertices in **model space**; its textures are the same
//! `Arc`-shared decoded images, so spawning a drum that is also placed statically
//! decodes nothing twice.
//!
//! A transform is translation + base orientation + spin about a local axis +
//! uniform scale. It is deliberately not a general matrix: a dynamic object is
//! a rigid prop-like thing, and the spin is a single axis-angle rotation. The
//! base orientation reorients the whole object, so a model built mouth-up can
//! turn about a horizontal axis; a yaw-only object (identity base, spin axis
//! Y) keeps exactly the transform it always had. The renderer composes
//! `view_projection * transform` into the existing `u_mvp` uniform per object,
//! so moving an object costs one uniform upload and never touches a vertex
//! buffer.
//!
//! Both use the same per-fragment lights and shadow maps. Transform changes
//! propagate to gameplay visibility, raster shadows and indirect lighting.

use std::collections::HashMap;
use std::sync::Arc;

mod grip;

use glam::{Mat4, Quat, Vec3};

use super::{LevelDef, Vertex};
pub use crate::engine::entity::DynamicId;
use crate::engine::gltf::PropModel;
use crate::engine::level::{LevelSurfaces, WaterVolumes};
use crate::engine::materials::{MaterialAlpha, MaterialEmission};
use crate::engine::props::{LoadedPropAsset, PropAssets};
use crate::engine::spatial::Aabb;

/// Slots reserved for doors, elevators, floats and other runtime entities.
///
/// The 64-door ceiling consumes 128 frame/leaf objects, so the former 128-slot
/// reserve is raised once to leave the same 128 slots for elevator landings and
/// other runtime entities. Static scenery remains batched, and the aggregate
/// dynamic mesh geometry budget is unchanged.
pub const MAX_RUNTIME_DYNAMIC_OBJECTS: usize = 256;

/// Most dynamic objects one scene holds.
///
/// All ordinary items and transient fracture visuals plus the dedicated
/// runtime reserve. Static scenery remains batched, and the aggregate dynamic
/// mesh geometry budget is unchanged.
pub const MAX_DYNAMIC_OBJECTS: usize =
    crate::engine::physics::MAX_ITEM_BODIES.saturating_add(MAX_RUNTIME_DYNAMIC_OBJECTS);

/// Most distinct dynamic meshes one scene holds, each with a vertex buffer.
///
/// One mesh per admitted object is legal, including separate door frames and
/// leaves. Aggregate geometry retains the former sixteen-model worst case;
/// many small movable models must not exhaust an unrelated demo-era slot cap.
/// Unreferenced asset slots may be replaced; live and registered slots stay stable.
pub const MAX_DYNAMIC_MESHES: usize = MAX_DYNAMIC_OBJECTS;

const FORMER_DYNAMIC_MESH_LIMIT: usize = 16;
const MAX_DYNAMIC_VERTEX_COUNT: usize =
    FORMER_DYNAMIC_MESH_LIMIT.saturating_mul(crate::engine::level::MAX_PROP_VERTICES);
const MAX_DYNAMIC_INDEX_COUNT: usize = FORMER_DYNAMIC_MESH_LIMIT
    .saturating_mul(crate::engine::gltf::MAX_REVIEWED_PROP_TRIANGLES)
    .saturating_mul(3);

/// Checks lengths, not allocated fixture geometry. Checked sums also protect
/// code-built registrations, whose callers do not pass through the GLB reader.
fn aggregate_geometry_admitted(counts: impl Iterator<Item = (usize, usize)>) -> Result<(), String> {
    let mut vertices = 0usize;
    let mut indices = 0usize;
    for (vertex_count, index_count) in counts {
        vertices = vertices
            .checked_add(vertex_count)
            .ok_or_else(|| "aggregate dynamic mesh vertex count overflow".to_string())?;
        indices = indices
            .checked_add(index_count)
            .ok_or_else(|| "aggregate dynamic mesh index count overflow".to_string())?;
    }
    if vertices > MAX_DYNAMIC_VERTEX_COUNT {
        return Err(format!(
            "aggregate dynamic mesh vertices {vertices} exceed {MAX_DYNAMIC_VERTEX_COUNT}"
        ));
    }
    if indices > MAX_DYNAMIC_INDEX_COUNT {
        return Err(format!(
            "aggregate dynamic mesh indices {indices} exceed {MAX_DYNAMIC_INDEX_COUNT}"
        ));
    }
    Ok(())
}

/// Degrees per second the demonstration drum turns.
pub const DEMO_SPIN_DEGREES_PER_SECOND: f32 = 12.0;

/// Catalogue id of the static prop the washer-drum demonstration is built around.
pub const DEMO_MACHINE_ID: &str = "core:washing_machine";

/// Catalogue id of the dynamic drum the demonstration spawns.
pub const DEMO_DRUM_ID: &str = "core:washer_drum";

/// Model-space axis an object spins about when the spawner does not name one:
/// the local Y axis, which is the yaw-only case every pre-existing caller uses.
const MODEL_Y_AXIS: [f32; 3] = [0.0, 1.0, 0.0];

/// Shortest model-space spin axis accepted, in metres. A zero-length axis has
/// no rotation to apply, so it is refused like any other malformed transform
/// value rather than normalising to NaN.
const SPIN_AXIS_EPSILON: f32 = 1e-6;

/// The orientation half of an oriented spawn: the base reorientation applied
/// after the spin, plus the model-space axis the spin turns about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpawnOrientation {
    /// Orientation applied after the spin (translate × base × spin × scale).
    pub base_rotation: Quat,
    /// Model-space axis the spin turns about; normalised on spawn.
    pub spin_axis: [f32; 3],
}

impl SpawnOrientation {
    /// The yaw-only orientation [`DynamicScene::spawn`] uses: identity base,
    /// local Y axis.
    pub const YAW_ONLY: Self = Self {
        base_rotation: Quat::IDENTITY,
        spin_axis: MODEL_Y_AXIS,
    };
}

/// Model-space height of the washing machine's porthole centre, in metres.
///
/// The drum is spawned on the porthole's axis so it turns inside the model's
/// cavity behind the front panel.
pub const WASHER_PORTHOLE_CENTRE_Y: f32 = 0.44;

/// Model-space inner radius of the washing machine's porthole opening.
///
/// The drum is scaled to pass through this opening with [`WASHER_DRUM_PORTHOLE_CLEARANCE`] to spare.
pub const WASHER_PORTHOLE_OPENING_RADIUS: f32 = 0.155;

/// Model-space depth of the machine's proud porthole bezel: the front ring
/// stands this far in front of the body's front panel. Mirrors
/// `drum_front - panel_z` in `build_washing_machine`.
pub const WASHER_PORTHOLE_BEZEL_DEPTH: f32 = 0.03;

/// Radial gap held between the drum and the porthole opening, in metres.
pub const WASHER_DRUM_PORTHOLE_CLEARANCE: f32 = 0.005;

/// How far the drum's mouth sits behind the machine's front panel, in model
/// space: the drum is inside the body, never protruding past its surface.
pub const WASHER_DRUM_MOUTH_RECESS: f32 = 0.02;

/// One primitive of a dynamic mesh: a texture slot, its emission, its alpha
/// contract and its slice of the model's index list.
///
/// Exactly [`crate::engine::render::PropMeshBatch`]'s submesh shape, minus the
/// pre-transformed vertices: the renderer reuses its material/emission routing
/// unchanged, so a dynamic object never grows a second material system. The
/// alpha contract is what lets a code-built object (a sauna door's glass panel)
/// draw in the sorted translucent pass: a moving transparent surface is a
/// normal material property, not a special case.
#[derive(Clone, Debug, PartialEq)]
pub struct DynamicSubmesh {
    /// Imported sidedness with conservative skin/morph bind-pose fallback.
    pub double_sided: bool,
    /// Shared scalar material response for every mesh route.
    pub response: crate::engine::materials::MaterialResponse,
    /// Index into [`DynamicMesh::textures`], or `None` for an untextured
    /// material (drawn through the shared white sheet).
    pub texture: Option<u16>,
    /// The material's own emission.
    pub emission: MaterialEmission,
    /// The material's alpha contract: opaque, cut-out or blended.
    pub alpha: MaterialAlpha,
    /// First index into [`DynamicMesh::indices`].
    pub first_index: u32,
    /// Number of indices in this submesh.
    pub index_count: u32,
}

/// One distinct model's geometry in **model space**, shared by every object
/// that uses it.
///
/// Vertices are never pre-transformed and never lit: the renderer uploads this
/// once per distinct model and every instance differs only in the matrix it
/// multiplies through `u_mvp`, so a moving object never rebuilds geometry.
#[derive(Debug)]
pub struct DynamicMesh {
    /// Catalogue model path, matching the static prop path's model key.
    pub model_path: String,
    /// Model-space vertices; the colour is albedo/tint only.
    pub vertices: Vec<Vertex>,
    /// Indices into [`Self::vertices`].
    pub indices: Vec<u16>,
    /// One entry per primitive, in index order.
    pub submeshes: Vec<DynamicSubmesh>,
    /// Decoded textures, indexed by [`DynamicSubmesh::texture`] and by
    /// [`MaterialEmission::mask`]. Shared with the model's other users.
    pub textures: Vec<Arc<crate::engine::loader::RawImage>>,
    /// Model-space bounds for culling and acceleration structures.
    pub bounds: Aabb,
    /// Model-space centre of the bounds.
    pub centre: [f32; 3],
    grip: std::sync::OnceLock<grip::Section>,
}

impl DynamicMesh {
    /// Builds the model-space mesh for one resolved prop asset.
    ///
    /// Vertex colours carry material albedo and tint. A model without a
    /// drawable primitive yields `None`.
    #[must_use]
    pub fn from_asset(asset: &LoadedPropAsset) -> Option<Self> {
        let textures = asset.model.textures.clone();
        // The primitive's own alpha contract, exactly as the importer read it:
        // a code-built model and an imported GLB classify identically now that
        // `alphaMode: "BLEND"` imports as a real translucent contract.
        let alphas: Vec<MaterialAlpha> = asset
            .model
            .submeshes
            .iter()
            .map(|submesh| submesh.alpha)
            .collect();
        Self::from_model(asset.model_path.clone(), &asset.model, textures, &alphas)
    }

    /// Builds the model-space mesh for a model the engine itself authored.
    ///
    /// `textures` are the decoded images the model's submeshes index, and
    /// `alphas[i]` is submesh `i`'s alpha contract (out-of-range entries are
    /// opaque). This is the constructor for code-built geometry — sauna door
    /// leaves and frames — and shares every downstream path with a GLB prop.
    #[must_use]
    pub fn from_model(
        model_path: String,
        model: &PropModel,
        textures: Vec<Arc<crate::engine::loader::RawImage>>,
        alphas: &[MaterialAlpha],
    ) -> Option<Self> {
        if model.submeshes.is_empty() || model.indices.is_empty() {
            return None;
        }
        let vertices: Vec<Vertex> = model
            .vertices
            .iter()
            .map(|vertex| Vertex {
                pos: vertex.pos,
                normal: vertex.normal.unwrap_or([0.0; 3]),
                color: vertex.color,
                uv: vertex.uv,
                ..Vertex::UNLIT
            })
            .collect();
        let submeshes: Vec<DynamicSubmesh> = model
            .submeshes
            .iter()
            .enumerate()
            .filter(|(_, submesh)| submesh.index_count > 0)
            .map(|(index, submesh)| DynamicSubmesh {
                // This route freezes the bind/default morph pose and does not
                // retain enough rig data to establish its outward orientation.
                double_sided: submesh.double_sided
                    || model.skin.is_some()
                    || !model.morph_targets.is_empty(),
                response: submesh.response,
                texture: submesh.texture,
                emission: submesh.emission,
                alpha: alphas.get(index).copied().unwrap_or(MaterialAlpha::OPAQUE),
                first_index: submesh.first_index,
                index_count: submesh.index_count,
            })
            .collect();
        if submeshes.is_empty() {
            return None;
        }
        let bounds = match model.bounds() {
            Some((low, high)) => Aabb {
                min: low,
                max: high,
            },
            None => Aabb::EMPTY,
        };
        let centre = if bounds.min.iter().all(|value| value.is_finite()) {
            [
                f32::midpoint(bounds.min[0], bounds.max[0]),
                f32::midpoint(bounds.min[1], bounds.max[1]),
                f32::midpoint(bounds.min[2], bounds.max[2]),
            ]
        } else {
            [0.0, 0.0, 0.0]
        };
        Some(Self {
            model_path,
            vertices,
            indices: model.indices.clone(),
            submeshes,
            textures,
            bounds,
            centre,
            grip: std::sync::OnceLock::new(),
        })
    }

    /// Number of draw calls one instance of this mesh submits.
    #[must_use]
    pub const fn draw_count(&self) -> usize {
        self.submeshes.len()
    }

    /// Distinct vertices one instance of this mesh submits, for the developer
    /// log and the frame counters.
    #[must_use]
    pub const fn vertex_count(&self) -> usize {
        self.vertices.len()
    }
}

/// Rotation matrix for one spin of `degrees` about a unit model-space `axis`.
///
/// The Y case is the dedicated yaw constructor every existing caller used, so
/// their transforms are bit-for-bit what they always were; any other axis goes
/// through the general axis-angle path.
fn spin_matrix(axis: Vec3, degrees: f32) -> Mat4 {
    let angle = degrees.to_radians();
    if axis == Vec3::Y {
        Mat4::from_rotation_y(angle)
    } else {
        Mat4::from_axis_angle(axis, angle)
    }
}

/// Normalizes an externally supplied pose without overflowing its norm.
/// Equivalent quaternion signs and signed zeroes share one transform/cache key.
fn normalized_pose_rotation(orientation: [f32; 4]) -> Option<Quat> {
    if !orientation.iter().all(|value| value.is_finite()) {
        return None;
    }
    let magnitude = orientation.into_iter().map(f32::abs).fold(0.0, f32::max);
    if magnitude == 0.0 {
        return None;
    }
    let normalized = Quat::from_array(orientation.map(|value| value / magnitude))
        .normalize()
        .to_array();
    let negate = normalized
        .iter()
        .rev()
        .find(|value| **value != 0.0)
        .is_some_and(|value| *value < 0.0);
    Some(Quat::from_array(normalized.map(|value| {
        if value == 0.0 {
            0.0
        } else if negate {
            -value
        } else {
            value
        }
    })))
}

fn validated_pose_rotation(translation: [f32; 3], orientation: [f32; 4]) -> Option<Quat> {
    if translation.iter().all(|value| value.is_finite()) {
        normalized_pose_rotation(orientation)
    } else {
        None
    }
}

#[derive(Debug)]
enum LightingRole {
    Architecture,
    Prop,
}

/// One live dynamic object: a shared model-space mesh plus its own transform,
/// spin and material overrides.
#[derive(Debug)]
pub struct DynamicObject {
    id: DynamicId,
    /// Retained objects can be suspended without releasing their resources.
    visible: bool,
    /// Retained independently of drawing, simulation and collision.
    pub(in crate::engine::render) occludes: bool,
    /// Registered architecture (doors, panels and lifts) retains full world lighting.
    lighting: LightingRole,
    /// Display-only attachments can cast shadows without intercepting shots.
    pub(in crate::engine::render) receives_impacts: bool,
    replica: grip::Replica,
    mesh_index: usize,
    mesh: Arc<DynamicMesh>,
    /// Shared by visibility, lighting and rendering until the next pose mutation.
    placement: std::sync::OnceLock<DynamicPlacement>,
    /// Raw interpolated input from the last successful visible publication.
    /// Other placement writers invalidate it when they change the transform.
    published_pose: Option<([u32; 3], [u32; 4])>,
    translation: Vec3,
    /// Orientation applied before the spin; identity for yaw-only objects.
    base_rotation: Quat,
    /// Unit model-space axis the spin turns about.
    spin_axis: Vec3,
    /// Accumulated spin angle about [`Self::spin_axis`], in degrees.
    spin_degrees: f32,
    scale: f32,
    spin_degrees_per_second: f32,
    emission: Option<MaterialEmission>,
    /// Runtime emission multiplier selected by a material-variant action.
    /// `1.0` until one does; multiplies the object override and each
    /// primitive's own material emission, so `0.0` switches the object's
    /// emission off.
    emission_scale: f32,
    albedo_tint: [f32; 3],
    /// Authored water-driven motion, for a floating prop. `None` for an
    /// ordinary spinning object.
    float: Option<FloatMotion>,
}

#[derive(Debug)]
struct DynamicPlacement {
    model: Mat4,
    centre: Vec3,
    bounds: Aabb,
}

/// One floating object's authored motion, resolved from the level once.
///
/// The motion has no horizontal freedom: the object stays at its authored
/// `(x, z)` and its height is a pure function of the water surface, the
/// authored draft and the bob phase, so per-frame integration can never drift.
/// Validation proves the swept footprint stays inside the water volume.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatMotion {
    /// Source placement also owns any authored lamp offsets.
    pub(in crate::engine::render) prop_index: usize,
    /// Authored world X/Z the object floats at.
    anchor: Vec3,
    /// Fallback height when no water is found under the anchor.
    dry_y: f32,
    draft: f32,
    bob_amplitude: f32,
    /// Bob angular rate, radians per second.
    bob_rate: f32,
    heel_amplitude: f32,
    /// Heel angular rate, radians per second.
    heel_rate: f32,
    /// Phase offset, radians.
    phase: f32,
}

impl FloatMotion {
    /// The object's translation at `seconds`: the water surface under the
    /// anchor (or the dry fallback), minus the draft, plus the bob.
    #[must_use]
    fn translation_at(&self, seconds: f32, water: &WaterVolumes) -> Vec3 {
        let bob = self.bob_amplitude * (seconds.mul_add(self.bob_rate, self.phase)).sin();
        let surface = water
            .surface_y_at(self.anchor.x, self.anchor.z)
            .unwrap_or(self.dry_y);
        Vec3::new(self.anchor.x, surface - self.draft + bob, self.anchor.z)
    }

    /// The object's heel angle at `seconds`, in degrees about its local Z.
    #[must_use]
    fn heel_at(&self, seconds: f32) -> f32 {
        self.heel_amplitude * (seconds.mul_add(self.heel_rate, self.phase)).sin()
    }
}

impl DynamicObject {
    pub(in crate::engine::render) const fn probe_lit(&self) -> bool {
        matches!(self.lighting, LightingRole::Prop)
    }

    /// This object's stable handle.
    #[must_use]
    pub const fn id(&self) -> DynamicId {
        self.id
    }

    /// Whether the retained object participates in drawing.
    #[must_use]
    pub const fn visible(&self) -> bool {
        self.visible && !matches!(self.replica, grip::Replica::Retired)
    }

    /// The shared model-space mesh this object draws.
    #[must_use]
    pub const fn mesh(&self) -> &Arc<DynamicMesh> {
        &self.mesh
    }

    /// This object's slot in [`DynamicScene::meshes`].
    #[must_use]
    pub const fn mesh_index(&self) -> usize {
        self.mesh_index
    }

    /// The catalogue model path this object draws.
    #[must_use]
    pub fn model_path(&self) -> &str {
        &self.mesh.model_path
    }

    /// The object's world transform: translate × base × spin × uniform scale.
    ///
    /// The spin is about [`Self::spin_axis`] in model space, then the base
    /// rotation reorients the spun object (so a mouth-up basket pitched 90
    /// degrees about X turns about the machine's front axis). A yaw-only
    /// object keeps exactly the transform it always had: an identity base, a
    /// Y axis and the dedicated `from_rotation_y` construction.
    #[must_use]
    pub fn transform(&self) -> Mat4 {
        self.placement().model
    }

    fn placement(&self) -> &DynamicPlacement {
        match &self.replica {
            grip::Replica::Tool(display) | grip::Replica::Carried(display) => display,
            grip::Replica::Physical | grip::Replica::Retired => self.physical_placement(),
        }
    }

    fn physical_placement(&self) -> &DynamicPlacement {
        self.placement.get_or_init(|| {
            let spin = spin_matrix(self.spin_axis, self.spin_degrees);
            let rotation = Mat4::from_quat(self.base_rotation).mul_mat4(&spin);
            let scale = Mat4::from_scale(Vec3::splat(self.scale));
            let translation = Mat4::from_translation(self.translation);
            self.measure_placement(translation.mul_mat4(&rotation).mul_mat4(&scale))
        })
    }

    fn measure_placement(&self, model: Mat4) -> DynamicPlacement {
        DynamicPlacement {
            centre: model.transform_point3(Vec3::from(self.mesh.centre)),
            bounds: super::props::transform_bounds(&self.mesh.bounds, &model),
            model,
        }
    }

    /// All pose writers pass here. Exact input bits keep even sub-epsilon
    /// motion correct while repeated solver/door poses retain shared results.
    fn set_placement(&mut self, translation: Vec3, rotation: Quat, spin_degrees: f32, scale: f32) {
        if self.translation.to_array().map(f32::to_bits) != translation.to_array().map(f32::to_bits)
            || self.base_rotation.to_array().map(f32::to_bits)
                != rotation.to_array().map(f32::to_bits)
            || self.spin_degrees.to_bits() != spin_degrees.to_bits()
            || self.scale.to_bits() != scale.to_bits()
        {
            let _previous = self.placement.take();
            self.published_pose = None;
        }
        self.translation = translation;
        self.base_rotation = rotation;
        self.spin_degrees = spin_degrees;
        self.scale = scale;
    }

    /// The transform's translation.
    #[must_use]
    pub const fn translation(&self) -> [f32; 3] {
        [self.translation.x, self.translation.y, self.translation.z]
    }

    /// The accumulated spin angle, in degrees, about [`Self::spin_axis`].
    #[must_use]
    pub const fn spin_degrees(&self) -> f32 {
        self.spin_degrees
    }

    /// The unit model-space axis this object spins about.
    #[must_use]
    pub const fn spin_axis(&self) -> [f32; 3] {
        [self.spin_axis.x, self.spin_axis.y, self.spin_axis.z]
    }

    /// The orientation applied before the spin; identity for yaw-only objects.
    #[must_use]
    pub const fn base_rotation(&self) -> Quat {
        self.base_rotation
    }

    /// The transform's uniform scale.
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    /// Yaw the object gains per second; zero means it stands still.
    #[must_use]
    pub const fn spin_degrees_per_second(&self) -> f32 {
        self.spin_degrees_per_second
    }

    /// The object-wide emission override, or `None` when each primitive draws
    /// its own material emission.
    #[must_use]
    pub const fn emission(&self) -> Option<MaterialEmission> {
        self.emission
    }

    /// The runtime emission scale; `1.0` until a material-variant action
    /// selects another value.
    ///
    /// The scale multiplies whichever emission [`Self::submesh_emission`]
    /// resolves for a primitive — the object override when one is set,
    /// otherwise the primitive's own material emission — so `0.0` switches
    /// the object's emission off and `1.0` leaves it untouched.
    #[must_use]
    pub const fn emission_scale(&self) -> f32 {
        self.emission_scale
    }

    /// Linear colour preset independent of illumination, alpha and emission.
    #[must_use]
    pub const fn albedo_tint(&self) -> [f32; 3] {
        self.albedo_tint
    }

    /// Selects the runtime emission scale, returning whether it was accepted.
    ///
    /// A finite, non-negative scale is stored; any other value is refused and
    /// the previous scale is kept, because a malformed multiplier would
    /// otherwise reach the emission uniform as a NaN or an inverted colour.
    pub fn set_emission_scale(&mut self, scale: f32) -> bool {
        if !scale.is_finite() || scale < 0.0 {
            return false;
        }
        self.emission_scale = scale;
        true
    }

    /// The emission a primitive draws with: the object override when set,
    /// otherwise the primitive's own material emission, multiplied by the
    /// runtime [`Self::emission_scale`].
    ///
    /// The default scale of `1.0` leaves the resolved emission arithmetically
    /// unchanged (a multiply by one is exact), so an object that never
    /// selected a variant draws exactly what it always did.
    #[must_use]
    pub fn emission_for(&self, primitive: MaterialEmission) -> MaterialEmission {
        let emission = self.emission.unwrap_or(primitive);
        MaterialEmission {
            intensity: emission.intensity * self.emission_scale,
            ..emission
        }
    }

    /// [`Self::emission_for`] for one of this object's primitives.
    #[must_use]
    pub fn submesh_emission(&self, submesh: &DynamicSubmesh) -> MaterialEmission {
        self.emission_for(submesh.emission)
    }

    /// The authored float motion, or `None` for an ordinary dynamic object.
    #[must_use]
    pub const fn float(&self) -> Option<&FloatMotion> {
        self.float.as_ref()
    }

    /// Captures pose and transformed vertex normals for diagnostic comparisons.
    /// This allocates JSON only when called; it performs no sampling or upload.
    #[must_use]
    pub fn diagnostic_lighting_snapshot(&self) -> serde_json::Value {
        let model = self.transform();
        let normal_model = super::normal::inverse_transpose(model).unwrap_or(Mat4::IDENTITY);
        let [normal_x, normal_y, normal_z, _translation] = normal_model.to_cols_array_2d();
        let bounds = self.world_bounds();
        let vertex_normals: Vec<_> = self
            .mesh
            .vertices
            .iter()
            .take(8)
            .map(|vertex| {
                serde_json::json!({
                    "local": vertex.normal,
                    "world": normal_model.transform_vector3(Vec3::from_array(vertex.normal))
                        .normalize_or_zero().to_array(),
                })
            })
            .collect();
        serde_json::json!({
            "model_path": self.model_path(),
            "live": {
                "visible": self.visible,
                "position": self.translation(),
                "orientation": model.to_scale_rotation_translation().1.to_array(),
                "scale": self.scale,
                "model": model.to_cols_array_2d(),
                "normal_model": [normal_x, normal_y, normal_z],
                "world_bounds": {"min": bounds.min, "max": bounds.max},
                "centre": self.centre().to_array(),
                "vertex_normals": vertex_normals,
            },
        })
    }

    /// World-space centre of the object's bounds.
    #[must_use]
    pub fn centre(&self) -> Vec3 {
        self.placement().centre
    }

    /// World-space AABB of the object's mesh for frustum culling.
    #[must_use]
    pub fn world_bounds(&self) -> Aabb {
        self.placement().bounds
    }
}

/// What one [`DynamicScene::update`] pass did, for the developer log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DynamicUpdate {
    /// Objects whose spin advanced their transform this pass.
    pub moved: usize,
}

/// Coalesced transform change for local water presentation. No geometry upload.
#[derive(Clone, Copy, Debug)]
pub struct WaterMotion {
    pub id: DynamicId,
    pub previous: Aabb,
    pub current: Option<Aabb>,
}

/// Bounded, deterministic collection of dynamic objects for one level.
///
/// Order is spawn order and stays stable: despawning preserves the relative
/// order of the survivors, so the draw list is reproducible for a given
/// sequence of spawns. Nothing here allocates while updating.
#[derive(Debug, Default)]
pub struct DynamicScene {
    water_interactions: bool,
    water_motion: Vec<WaterMotion>,
    water_motion_index: HashMap<DynamicId, usize>,
    objects: Vec<DynamicObject>,
    meshes: Vec<Arc<DynamicMesh>>,
    mesh_index_by_path: HashMap<String, usize>,
    /// Explicit registration returns a stable index that a caller may retain.
    /// Asset-cache eviction must never recycle one of these reserved slots.
    registered_meshes: Vec<usize>,
    /// Bumped on every structural change (spawn, despawn, clear, mesh
    /// registration). The renderer compares it to decide when to re-upload.
    revision: u64,
    next_id: u32,
    /// The water volumes floating props ride, resolved once when they spawn.
    /// Empty for a scene with no floats.
    water: WaterVolumes,
}

impl DynamicScene {
    /// An empty scene.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Detached successor for a proposed level install. Keep process-local
    /// handles monotonic without clearing the active scene before admission.
    pub(in crate::engine::render) fn replacement(&self) -> Self {
        Self {
            revision: self.revision.wrapping_add(1),
            next_id: self.next_id,
            ..Self::default()
        }
    }

    /// Enables a bounded pose queue only for wet levels; dry transforms add no work.
    pub fn enable_water_interactions(&mut self, enabled: bool) {
        self.water_interactions = enabled;
        self.water_motion.clear();
        self.water_motion_index.clear();
    }

    /// Drains this frame's changed subjects; stationary objects are never scanned.
    pub fn drain_water_motion(&mut self) -> impl Iterator<Item = WaterMotion> + '_ {
        self.water_motion_index.clear();
        self.water_motion.drain(..)
    }

    fn queue_water_motion(
        queue: &mut Vec<WaterMotion>,
        index: &mut HashMap<DynamicId, usize>,
        event: WaterMotion,
    ) {
        if let Some(previous) = index.get(&event.id).and_then(|slot| queue.get_mut(*slot)) {
            previous.current = event.current;
        } else if queue.len() < MAX_DYNAMIC_OBJECTS {
            let _previous = index.insert(event.id, queue.len());
            queue.push(event);
        }
    }

    /// Number of live objects.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.objects.len()
    }

    /// True when no object is live.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// The live objects, in stable spawn order.
    #[must_use]
    pub fn objects(&self) -> &[DynamicObject] {
        &self.objects
    }

    /// The distinct meshes this scene draws, in first-spawn order.
    #[must_use]
    pub fn meshes(&self) -> &[Arc<DynamicMesh>] {
        &self.meshes
    }

    /// Number of distinct meshes; the renderer keeps one GPU buffer per mesh.
    #[must_use]
    pub const fn mesh_count(&self) -> usize {
        self.meshes.len()
    }

    /// Draw calls the whole scene submits: one per object per primitive.
    #[must_use]
    pub fn draw_count(&self) -> usize {
        self.objects
            .iter()
            .filter(|object| object.visible)
            .map(|object| object.mesh.draw_count())
            .sum()
    }

    /// Distinct vertices the whole scene draws, summed over live objects.
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.objects
            .iter()
            .filter(|object| object.visible)
            .map(|object| object.mesh.vertex_count())
            .sum()
    }

    /// Structural revision, bumped whenever the mesh list or object list
    /// changes. The renderer re-uploads only when this differs from the
    /// revision it last uploaded.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// One object by handle.
    #[must_use]
    pub fn get(&self, id: DynamicId) -> Option<&DynamicObject> {
        self.objects.iter().find(|object| object.id == id)
    }

    /// Empties the scene. Meshes stay registered: a level's dynamic set is
    /// usually re-spawned from the same models.
    pub fn clear(&mut self) {
        if self.objects.is_empty() {
            return;
        }
        if self.water_interactions {
            for object in &self.objects {
                Self::queue_water_motion(
                    &mut self.water_motion,
                    &mut self.water_motion_index,
                    WaterMotion {
                        id: object.id,
                        previous: object.world_bounds(),
                        current: None,
                    },
                );
            }
        }
        self.objects.clear();
        self.bump();
    }

    /// Drops every registered mesh too. Called when a level is replaced.
    pub fn clear_all(&mut self) {
        self.objects.clear();
        self.water_motion.clear();
        self.water_motion_index.clear();
        self.meshes.clear();
        self.mesh_index_by_path.clear();
        self.registered_meshes.clear();
        self.water = WaterVolumes::new();
        self.bump();
    }

    /// Number of live floating objects.
    #[must_use]
    pub fn float_count(&self) -> usize {
        self.objects
            .iter()
            .filter(|object| object.float.is_some())
            .count()
    }

    /// Removes every floating object, keeping ordinary dynamic objects.
    ///
    /// Spawning floats is idempotent: a re-run clears the previous set first,
    /// so a level reload or a demonstration respawn cannot duplicate them.
    pub fn clear_floats(&mut self) {
        let before = self.objects.len();
        if self.water_interactions {
            for object in self.objects.iter().filter(|object| object.float.is_some()) {
                Self::queue_water_motion(
                    &mut self.water_motion,
                    &mut self.water_motion_index,
                    WaterMotion {
                        id: object.id,
                        previous: object.world_bounds(),
                        current: None,
                    },
                );
            }
        }
        self.objects.retain(|object| object.float.is_none());
        self.water = WaterVolumes::new();
        if self.objects.len() != before {
            self.bump();
        }
    }

    /// Spawns one floating object per placed prop that authors `float`.
    ///
    /// The model resolves through the shared [`PropAssets`] cache, so a duck
    /// model is decoded once for every placement. A prop whose model cannot
    /// resolve is reported once and skipped, exactly like the static path's
    /// fallback; validation makes that unreachable for a shipped level.
    /// Returns the number of floats spawned.
    pub fn spawn_floating_props(
        &mut self,
        level: &LevelDef,
        catalog: &crate::engine::loader::PropCatalog,
        assets: &mut PropAssets,
    ) -> usize {
        let water = WaterVolumes::from_level(level);
        let surfaces = LevelSurfaces::new(level);
        let mut spawned = 0usize;
        for (index, prop) in level.props.iter().enumerate() {
            let Some(float) = prop.float.as_ref() else {
                continue;
            };
            if !prop.x.is_finite() || !prop.y.is_finite() || !prop.z.is_finite() {
                continue;
            }
            let Some(model_path) = catalog
                .get(&prop.model)
                .model
                .filter(|path| !path.is_empty())
            else {
                continue;
            };
            let asset = match assets.resolve(&model_path) {
                Ok(asset) => asset,
                Err(error) => {
                    assets.report_failure(&model_path, &error);
                    continue;
                }
            };
            let dry_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y;
            let phase = float.phase.map_or_else(
                || {
                    // Deterministic per-placement phase: consecutive floats
                    // land on different points of the cycle with no random
                    // source and no cross-instance state.
                    let seed = u16::try_from(index).unwrap_or(u16::MAX);
                    (f32::from(seed) * 0.618_034_f32).fract() * std::f32::consts::TAU
                },
                |authored| authored * std::f32::consts::TAU,
            );
            let motion = FloatMotion {
                prop_index: index,
                anchor: Vec3::new(prop.x, 0.0, prop.z),
                dry_y,
                draft: float.draft,
                bob_amplitude: float.bob,
                bob_rate: std::f32::consts::TAU / float.bob_seconds,
                heel_amplitude: float.heel_degrees,
                heel_rate: std::f32::consts::TAU / float.heel_seconds,
                phase,
            };
            if self
                .spawn_floating(
                    &asset,
                    motion,
                    &water,
                    prop.rotation_degrees,
                    prop.scale,
                    prop.occludes,
                )
                .is_some()
            {
                spawned = spawned.saturating_add(1);
            }
        }
        if spawned > 0 {
            self.water = water;
        }
        spawned
    }

    /// Advances every floating object to `seconds` on its authored cycle.
    ///
    /// `seconds` is an absolute animation clock, not a per-frame delta: the
    /// pose is a pure function of time, so the motion cannot drift, cannot
    /// accumulate error and is identical at any frame rate. Returns how many
    /// objects moved.
    pub fn update_floats(&mut self, seconds: f32) -> usize {
        if self.water.is_empty() {
            return 0;
        }
        let animation_seconds = if seconds.is_finite() { seconds } else { 0.0 };
        let water = &self.water;
        let mut moved = 0usize;
        for object in &mut self.objects {
            let Some(float) = object.float else {
                continue;
            };
            let translation = float.translation_at(animation_seconds, water);
            let heel = float.heel_at(animation_seconds);
            let changed = (object.translation.x - translation.x).abs() > f32::EPSILON
                || (object.translation.y - translation.y).abs() > f32::EPSILON
                || (object.translation.z - translation.z).abs() > f32::EPSILON
                || (object.spin_degrees - heel).abs() > f32::EPSILON;
            let previous_bounds =
                (self.water_interactions && object.visible).then(|| object.world_bounds());
            object.set_placement(translation, object.base_rotation, heel, object.scale);
            if let Some(previous) = previous_bounds
                && changed
            {
                Self::queue_water_motion(
                    &mut self.water_motion,
                    &mut self.water_motion_index,
                    WaterMotion {
                        id: object.id,
                        previous,
                        current: Some(object.world_bounds()),
                    },
                );
            }
            if changed {
                moved = moved.saturating_add(1);
            }
        }
        moved
    }

    const fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Returns the shared mesh for `asset`, building it on first use.
    ///
    /// Registration is keyed by the model path, so two objects using the same
    /// model share one mesh — and one GPU buffer — even when they were resolved
    /// separately.
    fn mesh_for(&mut self, asset: &Arc<LoadedPropAsset>) -> Option<usize> {
        if let Some(index) = self.mesh_index_by_path.get(&asset.model_path).copied() {
            return Some(index);
        }
        let mesh = Arc::new(DynamicMesh::from_asset(asset)?);
        self.insert_mesh(mesh, false)
    }

    /// Reuses only an unreferenced asset-cache slot before growing the table.
    /// Object mesh indices and explicit registration handles remain stable.
    fn insert_mesh(&mut self, mesh: Arc<DynamicMesh>, registered: bool) -> Option<usize> {
        let index = self.mesh_slot(&mesh, None)?;
        self.install_mesh(index, mesh, registered);
        Some(index)
    }

    fn mesh_slot(&self, mesh: &DynamicMesh, replacing: Option<DynamicId>) -> Option<usize> {
        let reusable = self.meshes.iter().enumerate().find_map(|(slot, _)| {
            (!self.registered_meshes.contains(&slot)
                && !self
                    .objects
                    .iter()
                    .any(|object| object.mesh_index == slot && Some(object.id) != replacing))
            .then_some(slot)
        });
        let index = reusable
            .or_else(|| (self.meshes.len() < MAX_DYNAMIC_MESHES).then_some(self.meshes.len()))?;
        let counts = self
            .meshes
            .iter()
            .enumerate()
            .filter_map(|(slot, current)| {
                (slot != index).then_some((current.vertices.len(), current.indices.len()))
            })
            .chain(std::iter::once((mesh.vertices.len(), mesh.indices.len())));
        if let Err(reason) = aggregate_geometry_admitted(counts) {
            crate::engine::logging::warn_once(
                format!("dynamic-mesh-budget:{}", mesh.model_path),
                format!("[dynamic] cannot register `{}`: {reason}", mesh.model_path),
            );
            return None;
        }
        Some(index)
    }

    fn install_mesh(&mut self, index: usize, mesh: Arc<DynamicMesh>, registered: bool) {
        let path = mesh.model_path.clone();
        if let Some(previous) = self.meshes.get_mut(index) {
            let _old_index = self.mesh_index_by_path.remove(&previous.model_path);
            *previous = mesh;
        } else {
            self.meshes.push(mesh);
        }
        let _previous_value = self.mesh_index_by_path.insert(path, index);
        if registered {
            self.registered_meshes.push(index);
        }
        self.bump();
    }

    /// Registers a code-built model under `key`, returning its mesh index.
    ///
    /// Registration is idempotent: an already-registered key returns the
    /// existing mesh, so respawning a level's doors after a quality rebuild
    /// shares the geometry instead of duplicating it. `alphas[i]` is submesh
    /// `i`'s alpha contract.
    pub fn register_model(
        &mut self,
        key: &str,
        model: &PropModel,
        textures: Vec<Arc<crate::engine::loader::RawImage>>,
        alphas: &[MaterialAlpha],
    ) -> Option<usize> {
        if let Some(index) = self.mesh_index_by_path.get(key).copied() {
            if !self.registered_meshes.contains(&index) {
                self.registered_meshes.push(index);
            }
            return Some(index);
        }
        let mesh = Arc::new(DynamicMesh::from_model(
            key.to_string(),
            model,
            textures,
            alphas,
        )?);
        self.insert_mesh(mesh, true)
    }

    /// Spawns one object that draws an already-registered mesh.
    ///
    /// The same transform contract as [`Self::spawn_oriented`], but keyed by a
    /// mesh index from [`Self::register_model`] instead of a resolved asset.
    #[must_use]
    pub fn spawn_registered(
        &mut self,
        mesh_index: usize,
        translation: [f32; 3],
        orientation: SpawnOrientation,
        spin_degrees: f32,
        scale: f32,
    ) -> Option<DynamicId> {
        if self.objects.len() >= MAX_DYNAMIC_OBJECTS
            || !translation.iter().all(|value| value.is_finite())
            || !orientation.base_rotation.is_finite()
            || !orientation.spin_axis.iter().all(|value| value.is_finite())
            || !spin_degrees.is_finite()
            || !scale.is_finite()
            || scale <= 0.0
        {
            return None;
        }
        let axis = Vec3::from(orientation.spin_axis);
        if axis.length() < SPIN_AXIS_EPSILON {
            return None;
        }
        let mesh = self.meshes.get(mesh_index)?.clone();
        let id = DynamicId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        self.objects.push(DynamicObject {
            id,
            visible: true,
            lighting: LightingRole::Architecture,
            occludes: true,
            receives_impacts: true,
            replica: grip::Replica::Physical,
            mesh_index,
            mesh,
            placement: std::sync::OnceLock::new(),
            published_pose: None,
            translation: Vec3::from(translation),
            base_rotation: orientation.base_rotation,
            spin_axis: axis.normalize(),
            spin_degrees,
            scale,
            spin_degrees_per_second: 0.0,
            emission: None,
            emission_scale: 1.0,
            albedo_tint: [1.0; 3],
            float: None,
        });
        self.bump();
        Some(id)
    }

    /// Spawns one yaw-only dynamic object and returns its handle.
    ///
    /// The terse yaw-only spawn: identity base orientation, spin about the
    /// model's Y axis. See [`Self::spawn_oriented`] for the general case.
    #[must_use]
    pub fn spawn(
        &mut self,
        asset: &Arc<LoadedPropAsset>,
        translation: [f32; 3],
        yaw_degrees: f32,
        scale: f32,
        spin_degrees_per_second: f32,
    ) -> Option<DynamicId> {
        self.spawn_oriented(
            asset,
            translation,
            SpawnOrientation::YAW_ONLY,
            yaw_degrees,
            scale,
            spin_degrees_per_second,
        )
    }

    /// Spawns one dynamic object with an explicit [`SpawnOrientation`], and
    /// returns its handle.
    ///
    /// The orientation's `base_rotation` is applied after the spin (translate
    /// × base × spin × scale), so a model built mouth-up can be pitched onto a
    /// horizontal axis; its `spin_axis` is the model-space axis the object
    /// turns about and is normalised on spawn. `spin_degrees` is the initial
    /// angle about that axis.
    ///
    /// Returns `None` when the scene is full, when the model has nothing
    /// drawable, when the mesh budget is exhausted, or when any transform
    /// value is not finite — a malformed spawn degrades to "nothing spawned"
    /// instead of poisoning the draw list with NaN.
    #[must_use]
    pub fn spawn_oriented(
        &mut self,
        asset: &Arc<LoadedPropAsset>,
        translation: [f32; 3],
        orientation: SpawnOrientation,
        spin_degrees: f32,
        scale: f32,
        spin_degrees_per_second: f32,
    ) -> Option<DynamicId> {
        let SpawnOrientation {
            base_rotation,
            spin_axis,
        } = orientation;
        if self.objects.len() >= MAX_DYNAMIC_OBJECTS
            || !translation.iter().all(|value| value.is_finite())
            || !base_rotation.is_finite()
            || !spin_axis.iter().all(|value| value.is_finite())
            || !spin_degrees.is_finite()
            || !scale.is_finite()
            || !spin_degrees_per_second.is_finite()
            || scale <= 0.0
        {
            return None;
        }
        let axis = Vec3::from(spin_axis);
        if axis.length() < SPIN_AXIS_EPSILON {
            return None;
        }
        let mesh_index = self.mesh_for(asset)?;
        let mesh = self.meshes.get(mesh_index)?.clone();
        let candidate = self.spawn_candidate(
            mesh_index,
            mesh,
            translation,
            base_rotation,
            axis,
            spin_degrees,
            scale,
            spin_degrees_per_second,
        );
        Some(self.commit_model_spawn(candidate, None))
    }

    /// Prepare a runtime object without claiming its key, mesh slot, or water
    /// state. The caller can inspect its exact mesh and refuse the transaction.
    pub(in crate::engine::render) fn prepare_model_spawn(
        &self,
        asset: &Arc<LoadedPropAsset>,
        replacing: Option<DynamicId>,
        translation: [f32; 3],
        yaw_degrees: f32,
        rotation: Option<[f32; 4]>,
        scale: f32,
    ) -> Option<DynamicObject> {
        let replacing_live = replacing.is_some_and(|id| self.get(id).is_some());
        if (self.objects.len() >= MAX_DYNAMIC_OBJECTS && !replacing_live)
            || !translation.iter().all(|value| value.is_finite())
            || !yaw_degrees.is_finite()
            || !scale.is_finite()
            || scale <= 0.0
        {
            return None;
        }
        let (base_rotation, spin_degrees) = if let Some(quaternion) = rotation {
            (validated_pose_rotation(translation, quaternion)?, 0.0)
        } else {
            (Quat::IDENTITY, yaw_degrees)
        };
        let (index, mesh) =
            if let Some(index) = self.mesh_index_by_path.get(&asset.model_path).copied() {
                (index, Arc::clone(self.meshes.get(index)?))
            } else {
                let mesh = Arc::new(DynamicMesh::from_asset(asset)?);
                (self.mesh_slot(&mesh, replacing)?, mesh)
            };
        Some(self.spawn_candidate(
            index,
            mesh,
            translation,
            base_rotation,
            Vec3::Y,
            spin_degrees,
            scale,
            0.0,
        ))
    }

    /// Commit immediately after the caller admits the prepared candidate.
    pub(in crate::engine::render) fn commit_model_spawn(
        &mut self,
        candidate: DynamicObject,
        replacing: Option<DynamicId>,
    ) -> DynamicId {
        if let Some(id) = replacing {
            let _despawned = self.despawn(id);
        }
        let index = candidate.mesh_index;
        if self
            .meshes
            .get(index)
            .is_none_or(|mesh| !Arc::ptr_eq(mesh, &candidate.mesh))
        {
            self.install_mesh(index, Arc::clone(&candidate.mesh), false);
        }
        let id = candidate.id;
        self.next_id = self.next_id.wrapping_add(1);
        self.objects.push(candidate);
        self.bump();
        id
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "construct a detached object from validated spawn inputs"
    )]
    fn spawn_candidate(
        &self,
        mesh_index: usize,
        mesh: Arc<DynamicMesh>,
        translation: [f32; 3],
        base_rotation: Quat,
        axis: Vec3,
        spin_degrees: f32,
        scale: f32,
        spin_degrees_per_second: f32,
    ) -> DynamicObject {
        DynamicObject {
            id: DynamicId(self.next_id),
            visible: true,
            lighting: LightingRole::Prop,
            occludes: true,
            receives_impacts: true,
            replica: grip::Replica::Physical,
            mesh_index,
            mesh,
            placement: std::sync::OnceLock::new(),
            published_pose: None,
            translation: Vec3::from(translation),
            base_rotation,
            spin_axis: axis.normalize(),
            spin_degrees,
            scale,
            spin_degrees_per_second,
            emission: None,
            emission_scale: 1.0,
            albedo_tint: [1.0; 3],
            float: None,
        }
    }

    /// Spawns one floating prop at its water surface.
    ///
    /// The object is a normal dynamic object (shared mesh, transform-only
    /// updates) with a [`FloatMotion`]: `base_rotation` aims the model by its
    /// authored yaw, the spin axis is the model's local Z (its forward axis),
    /// and the spin angle is the authored heel. Returns the handle, or `None`
    /// when the scene is full or the model has nothing drawable.
    #[must_use]
    fn spawn_floating(
        &mut self,
        asset: &Arc<LoadedPropAsset>,
        motion: FloatMotion,
        water: &WaterVolumes,
        yaw_degrees: f32,
        scale: f32,
        occludes: bool,
    ) -> Option<DynamicId> {
        let translation = motion.translation_at(0.0, water);
        let id = self.spawn_oriented(
            asset,
            [translation.x, translation.y, translation.z],
            SpawnOrientation {
                base_rotation: Quat::from_rotation_y(yaw_degrees.to_radians()),
                spin_axis: [0.0, 0.0, 1.0],
            },
            motion.heel_at(0.0),
            scale,
            0.0,
        )?;
        if let Some(object) = self.objects.iter_mut().find(|object| object.id == id) {
            object.float = Some(motion);
            object.occludes = occludes;
        }
        Some(id)
    }

    /// Removes one object. Returns whether the handle was live; the surviving
    /// objects keep their relative order.
    pub fn despawn(&mut self, id: DynamicId) -> bool {
        let Some(index) = self.objects.iter().position(|object| object.id == id) else {
            return false;
        };
        let object = self.objects.remove(index);
        if self.water_interactions {
            Self::queue_water_motion(
                &mut self.water_motion,
                &mut self.water_motion_index,
                WaterMotion {
                    id,
                    previous: object.world_bounds(),
                    current: None,
                },
            );
        }
        drop(object);
        self.bump();
        true
    }

    /// Sets an object's transform (translation, spin about its own axis,
    /// uniform scale). The base orientation and spin axis are not changed here.
    ///
    /// Returns `false` for an unknown handle or a non-finite/negative-scale
    /// value.
    pub fn set_transform(
        &mut self,
        id: DynamicId,
        translation: [f32; 3],
        spin_degrees: f32,
        scale: f32,
    ) -> bool {
        if !translation.iter().all(|value| value.is_finite())
            || !spin_degrees.is_finite()
            || !scale.is_finite()
            || scale <= 0.0
        {
            return false;
        }
        let Some(object) = self.objects.iter_mut().find(|object| object.id == id) else {
            return false;
        };
        let previous_bounds =
            (self.water_interactions && object.visible).then(|| object.world_bounds());
        object.set_placement(
            Vec3::from(translation),
            object.base_rotation,
            spin_degrees,
            scale,
        );
        if let Some(previous) = previous_bounds {
            let current = object.world_bounds();
            if current != previous {
                Self::queue_water_motion(
                    &mut self.water_motion,
                    &mut self.water_motion_index,
                    WaterMotion {
                        id,
                        previous,
                        current: Some(current),
                    },
                );
            }
        }
        true
    }

    /// Sets an externally simulated rigid pose, preserving scale and materials.
    ///
    /// `orientation` is a quaternion in `[x, y, z, w]` order. Finite nonzero
    /// quaternions are normalized; invalid positions, zero/non-finite rotations
    /// and unknown handles leave the object unchanged. The absolute pose stops
    /// the object's procedural spin and floating motion. Bounds, visibility
    /// and lighting use this same transform during the next update, without
    /// rebuilding the mesh or changing the scene's geometry revision.
    pub fn set_pose(
        &mut self,
        id: DynamicId,
        translation: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        let Some(rotation) = validated_pose_rotation(translation, orientation) else {
            return false;
        };
        let Some(object) = self.objects.iter_mut().find(|object| object.id == id) else {
            return false;
        };
        // Resuming local authority over an equipped tool ends the guest view.
        object.replica = grip::Replica::Physical;
        Self::apply_pose(
            object,
            translation,
            rotation,
            self.water_interactions,
            &mut self.water_motion,
            &mut self.water_motion_index,
        );
        true
    }

    fn object_at<'a>(
        objects: &'a mut [DynamicObject],
        id: DynamicId,
        slot: &mut usize,
    ) -> Option<&'a mut DynamicObject> {
        if objects.get(*slot).is_none_or(|object| object.id != id) {
            *slot = objects.iter().position(|object| object.id == id)?;
        }
        objects.get_mut(*slot)
    }

    /// Restores and poses a visible model in one checked slot lookup. The
    /// hint is repaired if a prior removal shifted the survivor. Missing ids
    /// return `None`; an invalid pose still restores visibility as before.
    pub(in crate::engine::render) fn publish_visible_pose(
        &mut self,
        id: DynamicId,
        slot: &mut usize,
        translation: [f32; 3],
        orientation: [f32; 4],
    ) -> Option<bool> {
        let object = Self::object_at(&mut self.objects, id, slot)?;
        if !object.visible {
            object.visible = true;
        }
        let pose = (translation.map(f32::to_bits), orientation.map(f32::to_bits));
        if object.published_pose == Some(pose) {
            return Some(true);
        }
        let Some(rotation) = validated_pose_rotation(translation, orientation) else {
            return Some(false);
        };
        Self::apply_pose(
            object,
            translation,
            rotation,
            self.water_interactions,
            &mut self.water_motion,
            &mut self.water_motion_index,
        );
        object.published_pose = Some(pose);
        Some(true)
    }

    fn apply_pose(
        object: &mut DynamicObject,
        translation: [f32; 3],
        rotation: Quat,
        water_interactions: bool,
        water_motion: &mut Vec<WaterMotion>,
        water_motion_index: &mut HashMap<DynamicId, usize>,
    ) {
        let previous_bounds =
            (water_interactions && object.visible).then(|| object.physical_placement().bounds);
        object.set_placement(Vec3::from(translation), rotation, 0.0, object.scale);
        if let Some(previous) = previous_bounds {
            let current = object.physical_placement().bounds;
            if current != previous {
                Self::queue_water_motion(
                    water_motion,
                    water_motion_index,
                    WaterMotion {
                        id: object.id,
                        previous,
                        current: Some(current),
                    },
                );
            }
        }
        object.spin_degrees_per_second = 0.0;
        object.float = None;
    }

    /// Suspends or restores an object without changing its pose or resources.
    ///
    /// Hidden objects keep their handles and count against the scene budget.
    /// Visibility and lighting are refreshed on the next update; changing this
    /// flag never bumps the geometry revision or reloads the model.
    pub fn set_visible(&mut self, id: DynamicId, visible: bool) -> bool {
        let Some(object) = self.objects.iter_mut().find(|object| object.id == id) else {
            return false;
        };
        object.visible = visible;
        if !visible && self.water_interactions {
            Self::queue_water_motion(
                &mut self.water_motion,
                &mut self.water_motion_index,
                WaterMotion {
                    id,
                    previous: object.world_bounds(),
                    current: None,
                },
            );
        }
        true
    }

    /// Sets or clears an object's emission override. The override replaces
    /// every primitive's own material emission; `None` restores the model's.
    pub fn set_emission(&mut self, id: DynamicId, emission: Option<MaterialEmission>) -> bool {
        let Some(object) = self.objects.iter_mut().find(|object| object.id == id) else {
            return false;
        };
        object.emission = emission.map(MaterialEmission::sanitized);
        true
    }

    /// Selects an object's runtime emission scale, returning whether the
    /// object was live and the scale accepted.
    ///
    /// The scale multiplies the emission every primitive of that object
    /// resolves (see [`DynamicObject::submesh_emission`]); the default is
    /// `1.0`. A non-finite or negative scale is refused, exactly like a
    /// malformed transform.
    pub fn set_emission_scale(&mut self, id: DynamicId, scale: f32) -> bool {
        let Some(object) = self.objects.iter_mut().find(|object| object.id == id) else {
            return false;
        };
        object.set_emission_scale(scale)
    }

    /// Sets a bounded albedo preset while retaining the shared model buffers.
    pub fn set_albedo_tint(&mut self, id: DynamicId, tint: [f32; 3]) -> bool {
        if !tint
            .iter()
            .all(|channel| channel.is_finite() && (0.0..=1.0).contains(channel))
        {
            return false;
        }
        let Some(object) = self.objects.iter_mut().find(|object| object.id == id) else {
            return false;
        };
        object.albedo_tint = tint;
        true
    }

    /// Advances spinning objects before visibility and GPU synchronization.
    pub fn update(&mut self, delta_seconds: f32) -> DynamicUpdate {
        let step = if delta_seconds.is_finite() {
            delta_seconds.max(0.0)
        } else {
            0.0
        };
        let mut moved = 0_usize;
        for object in &mut self.objects {
            if object.spin_degrees_per_second != 0.0 && step > 0.0 {
                let advanced = step * object.spin_degrees_per_second;
                let spin_degrees = (object.spin_degrees + advanced).rem_euclid(360.0);
                object.set_placement(
                    object.translation,
                    object.base_rotation,
                    spin_degrees,
                    object.scale,
                );
                moved = moved.saturating_add(1);
            }
        }
        DynamicUpdate { moved }
    }

    /// Registers the dynamic drum inside every placed washing machine.
    ///
    /// The washer-drum demonstration, kept deliberately small: the machine
    /// itself stays an ordinary static level prop (occluding,
    /// collidable) and only the drum is dynamic. Placement is derived, not
    /// authored: the drum's axis is the machine's front axis through the
    /// porthole centre, its mouth is recessed behind the front panel so it
    /// never protrudes, and its scale keeps the basket just inside the
    /// opening. Moving or turning the machine moves the drum with no
    /// level-schema change. Returns how many objects were
    /// spawned.
    pub fn spawn_washer_drum_demo(
        &mut self,
        level: &LevelDef,
        catalog: &crate::engine::loader::PropCatalog,
        assets: &mut PropAssets,
    ) -> usize {
        let machine_path = catalog
            .get(DEMO_MACHINE_ID)
            .model
            .filter(|path| !path.is_empty());
        let drum_path = catalog
            .get(DEMO_DRUM_ID)
            .model
            .filter(|path| !path.is_empty());
        let (Some(resolved_machine_path), Some(resolved_drum_path)) = (machine_path, drum_path)
        else {
            return 0;
        };
        let drum_asset = match assets.resolve(&resolved_drum_path) {
            Ok(asset) => asset,
            Err(error) => {
                assets.report_failure(&resolved_drum_path, &error);
                return 0;
            }
        };
        let drum_radius = catalog.get(DEMO_DRUM_ID).size[0].max(0.0) * 0.5;
        let drum_length = catalog.get(DEMO_DRUM_ID).size[1].max(0.0);
        let machine_depth = catalog.get(DEMO_MACHINE_ID).size[2].max(0.0);
        // The drum is fitted to the porthole opening; a placed machine's own
        // scale multiplies both below, so a scaled machine keeps a
        // proportionally scaled drum.
        let unit_drum_scale = if drum_radius > 0.0 {
            (WASHER_PORTHOLE_OPENING_RADIUS - WASHER_DRUM_PORTHOLE_CLEARANCE).max(0.0) / drum_radius
        } else {
            0.0
        };
        if unit_drum_scale <= 0.0 {
            return 0;
        }
        let surfaces = LevelSurfaces::new(level);
        let mut spawned = 0usize;
        for prop in &level.props {
            if prop.model != DEMO_MACHINE_ID {
                continue;
            }
            // Only a placement that really resolves to the machine model gets a
            // drum: a level whose catalog maps the id elsewhere must not spawn
            // one against an unrelated model.
            match catalog.get(&prop.model).model {
                Some(path) if path == resolved_machine_path => {}
                _ => continue,
            }
            if !prop.x.is_finite()
                || !prop.y.is_finite()
                || !prop.z.is_finite()
                || !prop.rotation_degrees.is_finite()
                || !prop.pitch_degrees.is_finite()
                || !prop.roll_degrees.is_finite()
                || !prop.scale.is_finite()
                || prop.scale <= 0.0
            {
                continue;
            }
            let machine_scale = prop.scale;
            let drum_scale = unit_drum_scale * machine_scale;
            let panel_from_centre = machine_depth.mul_add(0.5, -WASHER_PORTHOLE_BEZEL_DEPTH);
            let local_z = drum_length.mul_add(
                -unit_drum_scale,
                panel_from_centre - WASHER_DRUM_MOUTH_RECESS,
            );
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
            let position = prop.placement_matrix(base_y).transform_point3(Vec3::new(
                0.0,
                WASHER_PORTHOLE_CENTRE_Y,
                local_z,
            ));
            let orientation = SpawnOrientation {
                base_rotation: prop
                    .orientation()
                    .mul_quat(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2)),
                spin_axis: MODEL_Y_AXIS,
            };
            let id = self.spawn_oriented(
                &drum_asset,
                position.to_array(),
                orientation,
                0.0,
                drum_scale,
                DEMO_SPIN_DEGREES_PER_SECOND,
            );
            if id.is_some() {
                spawned = spawned.saturating_add(1);
            }
        }
        spawned
    }
}
