//! Native SDL3/wgpu presentation and live scene rendering.
//!
//! The renderer stages a complete scene and publishes it after resource
//! admission. World, prop, character and decal pipelines share material and
//! lighting inputs. The lighting module owns GPU source lists, shadow and
//! probe resources and dispatch. Reflections use current scene geometry.
//! Post-processing consumes linear HDR and composites the HUD for display.

pub mod caustics;
pub mod character;
mod character_transparency;
mod compute;
pub mod decals;
#[cfg(feature = "visual-diagnostics")]
pub mod diagnostics;

#[cfg(feature = "visual-diagnostics")]
fn diagnostic_model_hidden(model: &str) -> bool {
    diagnostics::model_hidden(model)
}

#[cfg(not(feature = "visual-diagnostics"))]
const fn diagnostic_model_hidden(_model: &str) -> bool {
    false
}
pub mod dynamic;
pub mod effects;
pub mod environment;
mod flashlight;
mod gpu_timing;
mod lighting;
#[cfg(test)]
#[path = "../../tests/lighting_budget.rs"]
mod lighting_budget;
mod lighting_visibility;
pub mod material;
mod posed_ambient;
mod posed_topology;
mod posed_visibility;
pub mod postprocess;
pub mod prop_instances;
pub mod props;
#[cfg(test)]
#[path = "../../tests/ray_queries.rs"]
mod ray_queries;
mod readback;
pub mod reflections;
mod refraction;
pub mod renderer;
mod screen;
mod skinning;
pub mod sky;
pub mod surface;
pub mod texture;
pub mod ui;
pub mod water;
pub mod world;

pub use renderer::WgpuRenderer;

/// Byte size of one GPU record in a const buffer layout.
#[expect(
    clippy::as_conversions,
    reason = "Places' desktop targets use at most 64-bit usize, so a GPU record's size converts exactly to BufferAddress during const evaluation"
)]
pub(super) const fn buffer_element_bytes<T>() -> wgpu::BufferAddress {
    std::mem::size_of::<T>() as wgpu::BufferAddress
}
