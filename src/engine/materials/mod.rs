//! Surface materials and their texture images.
//!
//! A level never stores a physical image path. It references a **material id**
//! (`core:carpet_beige_01`), the asset catalog maps that material to a logical
//! **texture id** (`core:tex_carpet_beige_01`), the texture asset names the image
//! below the asset root, and this module resolves the whole chain into a
//! [`MaterialTable`] whose entries carry the decoded image, the world tiling
//! period and the static tint the renderer multiplies in.
//!
//! ```text
//! material id            core:carpet_beige_01        (levels store this)
//!     ↓                  assets/catalog.json
//! logical texture id     core:tex_carpet_beige_01
//!     ↓                  catalog `model` path, relative to the asset root
//! external image           environments/office/textures/floors/carpet_beige_01.webp
//!     ↓                  decoded once per session ([`TextureCache`])
//! decoded image          Arc<RawImage>, uploaded to one GPU texture per level
//! ```
//!
//! Ids are stable and physical paths are not: moving an image between directories
//! only requires updating the catalog, and replacing its pixels requires no
//! Rust change at all. Duplicate ids and dangling references are catalog
//! errors ([`crate::engine::assets::AssetCatalog`]); a missing or corrupt image at
//! runtime resolves to one conspicuous diagnostic texture plus a logged,
//! context-rich error — never a panic.
//!
//! Built-in materials and level-pack materials resolve through the same table:
//! a `pack:` material uses the pack's own encoded bytes, and everything else uses
//! the catalog. Geometry only ever sees table indices.
//!
//! Light fixture faces are the one other image the renderer loads per level: a
//! fixture's visible surface resolves through the same catalog, image loader and
//! session cache, but it is keyed by fixture family rather than by a level
//! material (see [`crate::engine::loader::resolve_fixture_sheets`]).
//!
//! Module layout
//! -------------
//! ```text
//! builtin.rs   fixed embedded PNG sheets and their build invariants
//! image.rs     PNG/WebP decode, PNG encode, the diagnostic sheet and the session cache
//! pack.rs      material definitions carried inside a level pack
//! resolve.rs   material id -> catalog -> texture -> decoded image
//! decal.rs     external PNG decal sheets
//! emission.rs  additive emission: how bright a surface reads
//! response.rs  lightweight normal/specular/roughness response and alpha mode
//! ```

mod builtin;
pub mod color;
mod decal;
mod emission;
pub(crate) mod fixture_sheets;
mod fluorescence;
mod ground;
mod image;
pub(crate) mod model_keys;
pub(crate) use image::{
    DecodedBatch, MAX_ENCODED_IMAGE_BYTES, decode_batch, decode_queue_size, level_decode_workers,
};
mod pack;
mod reflection;
mod resolve;
mod response;

pub(crate) use builtin::BuiltinImage;
pub(crate) use image::{load_celestial_relative, load_sky_relative};

pub use decal::{ResolvedDecalSheet, resolve_decal_sheet};
pub use emission::{
    DEFAULT_EMISSION_INTENSITY, MAX_EMISSION_COLOR, MAX_EMISSION_INTENSITY, MaterialEmission,
};
pub use fluorescence::{MAX_UV_RESPONSE, MaterialFluorescence};
pub use ground::GroundSurface;
pub use image::{
    RawImage, TextureCache, decode_image, decode_png, encode_png, load_image_relative,
    missing_texture,
};
pub use pack::{PackMaterialDef, PackMaterials, parse_materials_json};
pub use reflection::{
    DEFAULT_REFLECTION_STRENGTH, MAX_REFLECTION_STRENGTH, MaterialReflection, ReflectionMode,
};
pub(crate) use resolve::resolve_prop_materials;
pub use resolve::{
    MaterialTable, ResolvedMaterial, ResolvedTexture, TextureOrigin, check_texture_budget,
    check_texture_bytes, referenced_material_ids, resolve_materials,
};
pub use response::{
    AlphaMode, DEFAULT_ALPHA_CUTOFF, DEFAULT_NORMAL_STRENGTH, DEFAULT_ROUGHNESS, DEFAULT_SHINE,
    MAX_NORMAL_STRENGTH, MAX_ROUGHNESS, MAX_SHINE, MAX_SPECULAR, MaterialAlpha, MaterialResponse,
    roughness_from_shine, shine_from_roughness,
};

/// Cache/dedupe key of the one diagnostic texture every resolution failure
/// shares, so a broken level produces one GPU texture and one obvious pattern.
pub const MISSING_TEXTURE_KEY: &str = "core:tex_missing";

/// Default tint of a material that does not author one: no multiply.
pub const DEFAULT_TINT: [f32; 3] = [1.0, 1.0, 1.0];
