struct Updates {
    view: ProbeView,
    jobs: array<vec4<i32>,512>,
};
@group(0) @binding(0) var<uniform> updates: Updates;
@group(0) @binding(1) var results: texture_2d<f32>;
@group(0) @binding(2) var pool: texture_storage_2d<rgba16float,write>;

// This pass is ordered after every history read, with no in-place hazards
// and no copy of tiles whose probes were left alone this frame.
@compute @workgroup_size(8,9)
fn publish(@builtin(workgroup_id) group: vec3<u32>,@builtin(local_invocation_id) id: vec3<u32>) {
    let job = updates.jobs[group.x];
    let tile = probe_tile(updates.view,job.xyz,(job.w&1)!=0);
    let coord = vec2<i32>(id.xy);
    let work = vec2<i32>(i32(group.x%32u)*8,i32(group.x/32u)*12);
    let texel = textureLoad(results,work+coord,0);
    textureStore(pool,tile+coord,texel);
    if id.y==8u && id.x<3u {
        let status = textureLoad(results,work+vec2<i32>(4,8),0);
        let stratum = vec2<i32>(i32(status.w),9+i32(id.x));
        textureStore(pool,tile+stratum,textureLoad(results,work+stratum,0));
    }
}
