@group(0) @binding(0) var<uniform> updates: Updates;
@group(0) @binding(1) var results: texture_2d<f32>;
@group(0) @binding(2) var pool: texture_storage_2d<rgba16float,write>;

// Last word of the first intersection page header. Only publication
// writes this stamp. Every trace group in a dispatch sees the same value.
struct Dependency { reserved: vec4<u32>, versions: vec3<u32>, changed: atomic<u32> };
@group(0) @binding(3) var<storage,read_write> dependency: Dependency;

fn publish_stability(tile: vec2<i32>, work: vec2<i32>, status: vec4<f32>, complete: bool) {
    var stable = vec4<f32>(0.0);
    var changed = complete;
    if !complete {
        stable = textureLoad(results,work+vec2<i32>(5,16),0);
        let previous = textureLoad(results,work+vec2<i32>(6,16),0).x;
        changed = previous!=status.x;
        let phase = i32(max(0.0,status.w));
        for (var c=0; c<3; c++) {
            let old = textureLoad(results,work+vec2<i32>(8+c,17),0);
            let current = textureLoad(results,work+vec2<i32>(c,16),0);
            changed = changed || any(old!=current);
            let prior = textureLoad(results,work+vec2<i32>(11+c,17),0);
            let sample = textureLoad(results,work+vec2<i32>(phase,17+c),0);
            if any(prior!=sample) {stable.w=0.0;}
        }
        if status.y!=0.0 || changed {stable.w=0.0;}
    }
    if changed {atomicMax(&dependency.changed,updates.view.size_frame.w);}
    textureStore(pool,tile+vec2<i32>(5,0),stable);
}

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

// This pass is ordered after every history read, with no in-place hazards
// and no copy of tiles whose probes were left alone this frame.
@compute @workgroup_size(8,9)
fn publish(@builtin(workgroup_id) group: vec3<u32>,@builtin(local_invocation_id) id: vec3<u32>) {
    let job = updates.jobs[group.x];
    let tile = probe_tile(updates.view,job.xyz,(job.w&1)!=0);
    let coord = vec2<i32>(id.xy);
    let work = probe_work(group.x);
    let status = textureLoad(results,work+vec2<i32>(4,16),0);
    let phase = u32(max(status.w,0.0));
    let complete = complete_probe(job.w);
    if status.w == -2.0 {
        if id.y==8u && id.x==3u {
            let tag = textureLoad(results,work+vec2<i32>(3,16),0);
            let phase_stamp = textureLoad(results,work+vec2<i32>(5,16),0).x;
            textureStore(pool,tile+vec2<i32>(3,0),tag);
            textureStore(pool,tile+vec2<i32>(4,0),vec4<f32>(status.xyz,phase_stamp));
        }
        return;
    }
    if id.y==8u && id.x==5u {publish_stability(tile,work,status,complete);}
    if id.y==8u && complete {
        // A caster or switch cannot use the old angular strata or a single
        // phase as a replacement. Publish the eight new strata together.
        if id.x<5u {
            var summary = textureLoad(results,work+vec2<i32>(coord.x,16),0);
            var total = vec4<f32>(0.0);
            var failed = 0.0;
            for (var i=0;i<8;i++) {
                if id.x<3u {
                    total += textureLoad(results,work+vec2<i32>(i,17+coord.x),0);
                } else {
                    failed = max(failed,textureLoad(results,work+vec2<i32>(8+i,16),0).x);
                }
            }
            if id.x<3u {
                summary = total*0.125;
            } else if id.x==3u {
                if failed>=4.0/64.0 {summary.w = 0.0;}
            } else {
                if failed>=4.0/64.0 {summary.x = 0.0;}
                summary.y = failed;
                summary.z = 8.0;
            }
            textureStore(pool,tile+vec2<i32>(coord.x,0),summary);
        }
        for (var c=0;c<3;c++) {
            let bands = textureLoad(results,work+vec2<i32>(coord.x,17+c),0);
            textureStore(pool,tile+probe_stratum(coord.x,c),bands);
        }
    } else if id.y==8u {
        if id.x<5u {
            textureStore(pool,tile+vec2<i32>(coord.x,0),textureLoad(results,work+vec2<i32>(coord.x,16),0));
        }
        if id.x<3u {
            let stratum = vec2<i32>(i32(phase),17+coord.x);
            textureStore(pool,tile+probe_stratum(i32(phase),coord.x),textureLoad(results,work+stratum,0));
        }
    } else if status.w<0.0 || (u32(job.w)>>3u)!=0u {
        // A moving caster must not replace refined planes on the far side
        // of a probe. Missing history always needs every direction.
        let sectors = select(u32(job.w)>>3u,0xffffffu,status.w<0.0);
        for (var i=1u;i<=4u;i++) {
            let pixel = coord*2+probe_subcell(i);
            if (sectors & plane_sector(pixel))!=0u {
                let src = select(pixel,coord,status.w<0.0 && !complete);
                publish_plane(tile,pixel,textureLoad(results,work+src,0));
            }
        }
    } else if phase>=1u && phase<=4u {
        publish_plane(tile,coord*2+probe_subcell(phase),textureLoad(results,work+coord,0));
    }
}
