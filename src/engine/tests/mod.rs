mod animated_door;
mod arched_openings;
mod archive_budget;
mod attached_light_yaw;
mod authored_physics_removal;
mod automatic_reset;
mod caustics_metadata;
mod checkpoints;
mod dense_prop_receivers;
mod elevator_items;
mod entity_frame_publication;
mod entity_routes;
mod entity_sequences;
mod essential_recovery;
mod feltling;
mod flashlight_visibility;
mod floor_recovery;
mod fog_volumes;
mod gameplay_authoring;
mod guardrail_items;
mod held_auto_drop;
mod held_obstacle;
mod held_turn;
mod level_import;
pub(super) mod navigation_ai;
mod package_loading;
mod paths;
mod physics_clock;
mod player_item_contact;
mod posed_actor_reset;
mod project_contract;
mod prop_interactions;
mod prop_rotation;
mod release_contact;
mod shared_ai;
mod tool_impulse;
mod trigger_index;
mod trigger_occupants;

mod scripting;

mod navigation_layers;
mod project_package;

mod stacked_item_clearance;

mod carry_ownership;
mod carry_visibility;

mod water_motion;

mod collision_queries;

mod celestial_sources;

mod compact_lightmap_planes;
mod validation_order;

mod package_zstd;

mod constant_lightmap_tiles;

mod acoustics;

mod gpu_probe;

mod ai_travel;

mod script_progression;

mod entity_identity;

mod native_interaction;

mod tall_guest_stairs;

mod tall_guest_clearance;

mod tall_guest_player;

mod tall_guest_live_solids;

mod health;

mod static_circuit;

pub(super) struct Scratch(pub(super) std::path::PathBuf);

impl Scratch {
    pub(super) fn new() -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let name = format!(
            "places-engine-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        super::package::archive::create_temporary_directory(&base.join(name)).map(Self)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _cleanup = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn vertex_bits(v: super::render::Vertex) -> Vec<u32> {
    v.pos
        .into_iter()
        .chain(v.normal)
        .chain(v.uv)
        .chain(v.tangent)
        .chain([v.handedness])
        .chain(v.caustics_albedo)
        .chain(v.color)
        .map(f32::to_bits)
        .chain(v.lightmap.map(u32::from))
        .chain([u32::from(v.lightmap_page)])
        .collect()
}

pub(super) fn receiver_triangle(
    points: [[f32; 3]; 3],
    normal: Option<[f32; 3]>,
) -> crate::engine::gltf::PropModel {
    use crate::engine::{
        gltf::{PropModel, PropSubmesh, PropVertex},
        materials::{MaterialAlpha, MaterialEmission, MaterialResponse},
    };
    PropModel {
        vertices: points
            .map(|pos| PropVertex {
                pos,
                normal,
                color: [1.0; 4],
                uv: [0.0; 2],
            })
            .to_vec(),
        indices: vec![0, 1, 2],
        submeshes: vec![PropSubmesh {
            double_sided: false,
            response: MaterialResponse::default(),
            material: 0,
            texture: None,
            emission: MaterialEmission::default(),
            alpha: MaterialAlpha::OPAQUE,
            first_index: 0,
            index_count: 3,
        }],
        triangles: 1,
        materials: 1,
        ..PropModel::default()
    }
}
