struct Updates {
    view: ProbeView,
    jobs: array<vec4<i32>,512>,
};
@group(0) @binding(0) var<uniform> updates: Updates;
@group(0) @binding(1) var results: texture_2d<f32>;
@group(0) @binding(2) var pool: texture_storage_2d<rgba16float,write>;

// Each edge of the octahedron folds back on itself in reverse order.
// Populate the guard texels here so a gather can cross a fold continuously.
fn publish_plane(tile: vec2<i32>, pixel: vec2<i32>, plane: vec4<f32>) {
    let base = tile + PLANE_START;
    textureStore(pool,base+pixel,plane);
    let edge = (pixel==vec2<i32>(0)) | (pixel==vec2<i32>(15));
    let guard = select(vec2<i32>(-1),vec2<i32>(16),pixel==vec2<i32>(15));
    if edge.x {textureStore(pool,base+vec2<i32>(guard.x,15-pixel.y),plane);}
    if edge.y {textureStore(pool,base+vec2<i32>(15-pixel.x,guard.y),plane);}
    if all(edge) {textureStore(pool,base+vec2<i32>(15)-guard,plane);}
}

// Decode the octahedral direction at the texel centre in sixteenths.
fn plane_sector(pixel: vec2<i32>) -> u32 {
    let p = pixel*2-vec2<i32>(15);
    let z = 16-abs(p.x)-abs(p.y);
    let xy = select(abs(p),vec2<i32>(16)-abs(p.yx),z<0);
    let axis = select(select(0u,8u,xy.y>xy.x),16u,abs(z)>max(xy.x,xy.y));
    let octant = select(0u,1u,p.x>0) | select(0u,2u,p.y>0) | select(0u,4u,z>0);
    return 1u<<(axis+octant);
}

// This pass is ordered after every history read, with no in-place hazards
// and no copy of tiles whose probes were left alone this frame.
@compute @workgroup_size(8,9)
fn publish(@builtin(workgroup_id) group: vec3<u32>,@builtin(local_invocation_id) id: vec3<u32>) {
    let job = updates.jobs[group.x];
    let tile = probe_tile(updates.view,job.xyz,(job.w&1)!=0);
    let coord = vec2<i32>(id.xy);
    let work = vec2<i32>(i32(group.x%32u)*8,i32(group.x/32u)*12);
    let status = textureLoad(results,work+vec2<i32>(4,8),0);
    let phase = u32(max(status.w,0.0));
    if id.y==8u {
        if id.x<5u {
            textureStore(pool,tile+vec2<i32>(coord.x,0),textureLoad(results,work+coord,0));
        }
        if id.x<3u {
            let stratum = vec2<i32>(i32(phase),9+coord.x);
            textureStore(pool,tile+probe_stratum(i32(phase),coord.x),textureLoad(results,work+stratum,0));
        }
    } else if status.w<0.0 || (u32(job.w)>>3u)!=0u {
        // A moving caster must not replace refined planes on the far side
        // of a probe. Missing history always needs every direction.
        let sectors = select(u32(job.w)>>3u,0xffffffu,status.w<0.0);
        let plane = textureLoad(results,work+coord,0);
        for (var i=1u;i<=4u;i++) {
            let pixel = coord*2+probe_subcell(i);
            if (sectors & plane_sector(pixel))!=0u { publish_plane(tile,pixel,plane); }
        }
    } else if phase>=1u && phase<=4u {
        publish_plane(tile,coord*2+probe_subcell(phase),textureLoad(results,work+coord,0));
    }
}
