@group(4) @binding(13) var irradiance: texture_2d<f32>;
@group(4) @binding(14) var<uniform> probe_view: ProbeView;
@group(4) @binding(15) var probe_sampler: sampler;

fn support_taps(base: vec3<i32>, step: vec3<f32>, group: u32, outer: bool) -> u32 {
    return active_corners(probe_view,base,step,group);
}

fn test_probe_path(point: vec3<f32>, n: vec3<f32>, a: vec3<f32>, b: vec3<f32>, cell: vec3<i32>, outer: bool) -> bool {
    return segment_visibility(a,b,probe_view.counts.xyz,0u)>0.0;
}
