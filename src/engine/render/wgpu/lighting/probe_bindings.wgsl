struct Updates {
    view: ProbeView,
    jobs: array<vec4<i32>,512>,
};
@group(0) @binding(5) var<storage,read> sources: Lights;
@group(0) @binding(6) var<storage,read> world_membership: array<u32>;
@group(0) @binding(7) var shadow_maps: texture_depth_2d_array;
@group(0) @binding(8) var depth_sampler: sampler_comparison;
@group(0) @binding(9) var<uniform> updates: Updates;
@group(0) @binding(10) var history: texture_2d<f32>;
@group(0) @binding(11) var results: texture_storage_2d<rgba16float,write>;
