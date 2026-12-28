const PRIMARY_LOOKUP = true;
@group(0) @binding(10) var<storage,read_write> jobs: Queue;

fn resolve_support(at: vec2<i32>, p: vec3<f32>, n: vec3<f32>, code: u32,
                   visible: u32, missed: u32, eligible: u32, local_only: bool) {
    // Missing paths, coarse support and diagnostics go through the same
    // general sampling code as the forward pass. Return here only where
    // the fine grid is sufficient on its own.
    let mode = probe_view.controls.x;
    if missed==0u && (mode<4u || mode>6u) && probe_coverage(p,false)>=1.0 {
        let material = select(material_axis(code),n,code==0u);
        let fine = near_lighting(p,n,material,visible);
        if fine.weight>=fine_support(local_only) {
            textureStore(answers,at,vec4<f32>(fine.energy,-1.0));
            return;
        }
    }
    // A newly visible model can cover many pixels but only a few
    // coarse path tiles. Spread their requests over a 4 by 2 footprint
    // before the shared refresh. Only the list is shared. Refinement
    // still tests every contributing segment at the actual pixel.
    if local_only && probe_coverage(p,true)>0.0 {
        let step = probe_step(probe_view,true);
        let corner = vec3<i32>(at.x&1,(at.x>>1u)&1,at.y&1);
        let base = vec3<i32>(floor((p+n*step*0.28)/step-PROBE_CENTER));
        let cell = base+corner;
        if dot(probe_position(probe_view,cell,true)-p,n)>0.0 {
            _ = path_slot(p,n,cell,true);
        }
    }
    // 256 workgroups of 64 threads per row. A 2D dispatch keeps the
    // maximum group count within portable limits even on a 4K target.
    let slot = atomicAdd(&jobs.primary.size,1u);
    if slot==0u {
        jobs.primary.width = 256u;
        jobs.primary.depth = 1u;
    }
    if (slot&16383u)==0u {atomicMax(&jobs.primary.height,(slot>>14u)+1u);}
    let address = u32(at.x)+textureDimensions(receivers).x*u32(at.y);
    // Only these unresolved paths may update the exact endpoint history.
    let remember = missed & eligible;
    jobs.pixels[slot] = vec2<u32>(address,visible | (missed<<8u) | (remember<<16u));
}

override receiver_edge: u32 = 16u;
@compute @workgroup_size(receiver_edge,receiver_edge)
fn visibility(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy>=textureDimensions(receivers)) {return;}
    let at = vec2<i32>(id.xy);
    let sample = textureLoad(receivers,at,0);
    dense_paths = (sample.w & DENSE_PATHS)!=0u;
    let dims = textureDimensions(receivers);
    let area = dims.x*dims.y;
    let capacity = arrayLength(&jobs.pixels);
    let size = probe_view.size_frame.xyz;
    let history = capacity>=area*3u+size.x*size.y*size.z;
    let index = area+2u*(id.x+id.y*dims.x);
    let axes = textureLoad(directions,at,0);
    let n = bitcast<vec3<f32>>(axes.xyz);
    if probe_view.size_frame.x==0u || all(n==vec3<f32>(0.0)) || probe_view.controls.x==1u {
        if history {jobs.pixels[index+1u] = vec2<u32>(0u);}
        textureStore(answers,at,vec4<f32>(0.0));
        return;
    }
    let p = bitcast<vec3<f32>>(sample.xyz);
    let step = probe_step(probe_view,false);
    let code = sample.w >> 16u;
    let bias = vec3<i32>((vec3<u32>(code)>>vec3<u32>(0u,2u,4u)) & vec3<u32>(3u))-1;
    let base = vec3<i32>(floor(p/step-PROBE_CENTER))+bias;
    let low = (vec3<f32>(base)+PROBE_CENTER)*step-p;
    var visible = sample.w & 255u;
    var todo = (sample.w >> 8u) & 255u;
    var missed = 0u;
    // Only exact triangle tests are reusable. Plane decisions, tags and
    // current lighting come from this frame, including for a fixed eye.
    var eligible = 0u;
    let rel = base-probe_minimum(probe_view,false);
    if history && todo!=0u && all(rel>=vec3<i32>(0)) && all(rel<vec3<i32>(size)) {
        let slot = vec3<u32>(rel);
        let cell = slot.x+size.x*(slot.y+size.y*slot.z);
        let status = jobs.pixels[capacity-1u-cell];
        let center = probe_position(probe_view,base,false)+step*0.5;
        eligible = todo & octant_taps(status,p,center);
        if eligible!=0u {
            let xy = jobs.pixels[index];
            let prior = jobs.pixels[index+1u];
            if all(vec3<u32>(xy,prior.x)==sample.xyz) && (prior.y>>16u)==code {
                let known = eligible & (prior.y>>8u);
                visible |= known & prior.y;
                todo &= ~known;
                // Touch the shared tile on the usual staggered cadence.
                // Exact answers need no repeat triangle tests to keep it warm.
                if (((id.y>>4u)+probe_view.size_frame.w)&7u)==0u {
                    var warm = known;
                    while warm!=0u {
                        let tap = firstTrailingBit(warm);
                        warm &= warm-1u;
                        let side = vec3<i32>((vec3<u32>(tap)>>vec3<u32>(0u,1u,2u)) & vec3<u32>(1u));
                        _ = path_slot(p,n,base+side,false);
                    }
                }
            }
        }
    }
    while todo!=0u {
        let i = firstTrailingBit(todo);
        todo &= todo-1u;
        let side = vec3<i32>((vec3<u32>(i)>>vec3<u32>(0u,1u,2u)) & vec3<u32>(1u));
        let delta = low+step*vec3<f32>(side);
        let a = p+delta;
        let b = a-receiver_to_probe(delta);
        let path = addressed_path(p,n,a,b,base+side,false);
        if path==PATH_CLEAR {visible |= 1u<<i;}
        if path==PATH_UNKNOWN {missed |= 1u<<i;}
    }
    if history {
        let solved = eligible & ~missed;
        jobs.pixels[index] = sample.xy;
        jobs.pixels[index+1u] = vec2<u32>(sample.z,(code<<16u) | (solved<<8u) | (visible & solved));
    }
    resolve_support(at,p,n,axes.w,visible,missed,eligible,(sample.w & LOCAL_PROBES)!=0u);
}
