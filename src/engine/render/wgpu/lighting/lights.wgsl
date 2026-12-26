// Light data and grid metadata are shared by compute and all world views.
// Axes are world-space half vectors. Kind 0 = isotropic, 1 = ceiling,
// 2 = directional, 3 = glow, 4 = cabin, 5/6 = player/peer spotlight.
// Shadow layer indices are stored plus one.
struct LiveLight {
    position_range: vec4<f32>,
    radiance_extent: vec4<f32>,
    axis_u: vec4<f32>,
    axis_v: vec4<f32>,
    direction_far: vec4<f32>,
    flags: vec4<u32>,
    focus: vec4<f32>,
};
struct Cabin {
    bounds: vec4<f32>,
    portal: vec4<f32>,
    doors: vec4<f32>,
};
struct Lights {
    grid: vec4<u32>,
    counts: vec4<u32>,
    cabin: Cabin,
    items: array<LiveLight>,
};

const CLUSTER_NEAR: f32 = 0.125;
const CLUSTER_LOG_RANGE: f32 = 11.0;

fn cluster_slice(depth: f32, slices: u32) -> u32 {
    let unit = log2(max(depth, CLUSTER_NEAR) / CLUSTER_NEAR) / CLUSTER_LOG_RANGE;
    return min(u32(max(0.0, unit) * f32(slices)), slices - 1u);
}
