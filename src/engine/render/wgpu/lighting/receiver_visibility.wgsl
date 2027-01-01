const PRIMARY_LOOKUP = true;
@group(0) @binding(10) var<storage,read_write> jobs: Queue;

fn band_changed(base: vec3<i32>, outer: bool, extended: bool) -> bool {
    let cell = support_cell(base,outer);
    if cell>=CELL_CAPACITY {return true;}
    let mask = select(1u,15u,extended);
    return (diffuse_history[cell].x & mask)!=0u;
}

// The guide is selected from visible coarse contributors. Their inputs
// are unchanged at this point. Check the fine sites and the segment from
// this actual receiver, which can be outside the guided cell.
fn guide_changed(p: vec3<f32>, index: u32) -> bool {
    if (diffuse_history[index].x&16u)!=0u {return true;}
    let low = probe_view.pose_sweep[0];
    if low.w==0.0 {return false;}
    let cell = domain_origin(probe_view,index,false);
    let a = probe_position(probe_view,cell,false);
    let guard = max(vec3<f32>(0.001),max(abs(a),abs(p))*0.00001);
    return all(max(p,a+probe_step(probe_view,false))+guard>=low.xyz)
        && all(min(p,a)-guard<=probe_view.pose_sweep[1].xyz);
}

// This is a one-frame handoff. The endpoint record supplies the exact
// position, axis and flags. The extra two words hold the material normal,
// frame and previously stored answer. Never carry it over a missed frame.
fn reuse_energy(at: vec2<i32>, p: vec3<f32>, n: vec3<f32>, sample: vec4<u32>,
                material: u32, index: u32, area: u32, offset: u32) -> bool {
    if has_history(arrayLength(&jobs.pixels),area) {
        let previous = jobs.pixels[index+1u];
        if any(vec3<u32>(jobs.pixels[index],previous.x)!=sample.xyz)
                || (previous.y>>22u)!=(sample.w>>22u) {return false;}
    } else if any(vec4<u32>(diffuse_history[offset+2u],diffuse_history[offset+3u])!=sample) {
        return false;
    }
    let stamp = diffuse_history[offset];
    if stamp.y!=material || stamp.x==0u || stamp.x+1u!=probe_view.size_frame.w {return false;}
    let saved = diffuse_history[offset+1u];
    let guide = saved.y>>16u;
    let inner = probe_step(probe_view,false);
    let base = vec3<i32>(floor((p+n*inner*0.56)/inner-PROBE_CENTER));
    if band_changed(base,false,false) {return false;}
    if guide!=0u {
        let far = probe_step(probe_view,true);
        let outer = vec3<i32>(floor((p+n*far*0.28)/far-PROBE_CENTER));
        if band_changed(outer,true,true) {return false;}
        if guide>1u && guide_changed(p,guide-2u) {return false;}
        // Match the extended search's arithmetic at cell boundaries.
        let alt = vec3<i32>(floor(p/inner+n*0.56-PROBE_CENTER));
        if band_changed(alt,false,true) {return false;}
    }
    diffuse_history[offset].x = probe_view.size_frame.w;
    let energy = vec3<f32>(unpack2x16float(saved.x),unpack2x16float(saved.y&65535u).x);
    textureStore(answers,at,vec4<f32>(energy,-1.0));
    return true;
}

fn resolve_support(at: vec2<i32>, p: vec3<f32>, n: vec3<f32>, code: u32,
                   visible: u32, missed: u32, eligible: u32, local_only: bool, record: u32,
                   supported: bool, gained: bool) {
    // Missing paths, coarse support and diagnostics go through the same
    // general sampling code as the forward pass. Return here only where
    // the fine grid is sufficient on its own.
    let mode = probe_view.controls.x;
    if supported && missed==0u && (mode<4u || mode>6u) && probe_coverage(p,false)>=1.0 {
        let material = select(material_axis(code),n,code==0u);
        let fine = near_lighting(p,n,material,visible);
        if fine.weight>=fine_support(local_only) {
            if record!=0u {save_energy(record,fine.energy,code,0u);}
            textureStore(answers,at,vec4<f32>(fine.energy,-1.0));
            return;
        }
    }
    // Preserve all eight requests across a 4 by 2 footprint of leaders.
    // This warms the lists without accepting any coarse segment early.
    if local_only && probe_coverage(p,true)>0.0 {
        let step = probe_step(probe_view,true);
        let block = select(at,at/2,share_receivers());
        let corner = vec3<i32>(block.x&1,(block.x>>1u)&1,block.y&1);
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
    let flags = visible | (missed<<8u) | (remember<<16u);
    jobs.pixels[slot] = vec2<u32>(address,flags | select(0u,GAINED_SUPPORT,gained));
}

fn share_receivers() -> bool {
    return probe_view.fine_filter!=TRILINEAR && probe_view.controls.x==0u;
}

// Only share diffuse lighting on a single nearby plane. Silhouettes,
// creases and normal-map detail get their own searches.
fn can_share(at: vec2<i32>, sample: vec4<u32>, axes: vec4<u32>, p: vec3<f32>, n: vec3<f32>) -> bool {
    let anchor = at & vec2<i32>(-2);
    let first = textureLoad(receivers,anchor,0);
    if first.w!=sample.w {return false;}
    let other = bitcast<vec3<f32>>(first.xyz);
    let d = other-p;
    if dot(d,d)>0.03*0.03 || abs(dot(d,n))>0.0002 {return false;}
    let axis = textureLoad(directions,anchor,0);
    if any(axes.xyz!=axis.xyz) {return false;}
    if axis.w==axes.w {return true;}
    let m = select(material_axis(axes.w),n,axes.w==0u);
    let b = select(material_axis(axis.w),n,axis.w==0u);
    return dot(m,b)>0.999;
}

@group(0) @binding(16) var<uniform> receiver_origin: vec2<u32>;
override receiver_edge: u32 = 16u;
@compute @workgroup_size(receiver_edge,receiver_edge)
fn visibility(@builtin(global_invocation_id) thread: vec3<u32>) {
    let dims = textureDimensions(receivers);
    var id = thread.xy+receiver_origin;
    if any(id>=dims) {return;}
    let share = share_receivers();
    if share {
        // Keep leaders in one group and their three neighbours nearby in
        // the texture cache. The last tile can be partial on either axis.
        let span = vec2<u32>(2u*receiver_edge);
        let origin = (id/span)*span;
        let local = id-origin;
        let even = (min(span,dims-origin)+1u)/2u;
        let odd = select(vec2<u32>(0u),vec2<u32>(1u),local>=even);
        id = origin+2u*(local-odd*even)+odd;
    }
    let at = vec2<i32>(id);
    var sample = textureLoad(receivers,at,0);
    dense_paths = (sample.w & DENSE_PATHS)!=0u;
    local_receiver = (sample.w & LOCAL_PROBES)!=0u;
    let area = dims.x*dims.y;
    let capacity = arrayLength(&jobs.pixels);
    let size = probe_view.size_frame.xyz;
    let steady = probe_view.previous[1].w;
    let history = !transient_view && steady>0 && has_history(capacity,area);
    let index = area+2u*(id.x+id.y*dims.x);
    // The blend pass tests the same clear sentinel before it can
    // read an answer. Opaque holes must still clear their screen slot.
    if sample.w==0x00800000u && probe_view.controls.x==0u {return;}
    let axes = textureLoad(directions,at,0);
    if all(axes.xyz==vec3<u32>(0u)) {
        if history {jobs.pixels[index+1u] = vec2<u32>(0u);}
        textureStore(answers,at,vec4<f32>(0.0));
        return;
    }
    let n = bitcast<vec3<f32>>(axes.xyz);
    let p = bitcast<vec3<f32>>(sample.xyz);
    if share && any((id&vec2<u32>(1u))!=vec2<u32>(0u)) && can_share(at,sample,axes,p,n) {
        if history {jobs.pixels[index+1u] = vec2<u32>(0u);}
        textureStore(answers,at,vec4<f32>(0.0,0.0,0.0,SHARED_RECEIVER));
        return;
    }
    if water_visibility_only(sample.w) {
        let offset = water_record(at,n);
        if offset!=0u {
            let frame = diffuse_history[offset+2u].x;
            let saved = diffuse_history[offset+1u];
            let step = probe_step(probe_view,false);
            let base = vec3<i32>(floor((p+n*step*0.56)/step-PROBE_CENTER));
            if frame!=0u && frame+1u==probe_view.size_frame.w && (saved.y>>8u)==exact_axis(n)
                && all(vec3<u32>(diffuse_history[offset],saved.x)==sample.xyz) && !band_changed(base,false,false) {
                diffuse_history[offset+2u].x = probe_view.size_frame.w;
                textureStore(answers,at,vec4<f32>(0.0,0.0,0.0,f32((saved.y&255u)+1u)));
                return;
            }
        }
    }
    let record = energy_slot(at,sample.w);
    if record!=0u {
        let axis = exact_axis(n);
        sample.w |= axis<<28u;
        if axis!=0u && reuse_energy(at,p,n,sample,axes.w,index,area,record) {return;}
        if !history {
            diffuse_history[record].x = 0u;
            diffuse_history[record+2u] = sample.xy;
            diffuse_history[record+3u] = sample.zw;
        }
    }
    // Plane-visible weights are a lower bound. Resolving uncertain paths
    // can only add support. Defer radiance until one pass owns the answer.
    let mask = receiver_mask(p,n);
    sample.w |= mask.flags;
    let supported = mask.support>=fine_support(local_receiver);
    let empty = (sample.w & EMPTY_HEMISPHERE)!=0u;
    if empty || probe_view.size_frame.x==0u || all(n==vec3<f32>(0.0)) || probe_view.controls.x==1u {
        if history {jobs.pixels[index+1u] = vec2<u32>(0u);}
        // A known empty result is resolved, unlike an uncovered sample.
        textureStore(answers,at,vec4<f32>(0.0,0.0,0.0,select(0.0,-1.0,empty)));
        return;
    }
    let step = probe_step(probe_view,false);
    let code = sample.w >> 16u;
    let bias = vec3<i32>((vec3<u32>(code)>>vec3<u32>(0u,2u,4u)) & vec3<u32>(3u))-1;
    let base = vec3<i32>(floor(p/step-PROBE_CENTER))+bias;
    let low = (vec3<f32>(base)+PROBE_CENTER)*step-p;
    var visible = sample.w & 255u;
    var todo = (sample.w >> 8u) & 255u;
    var missed = 0u;
    // An invalidated answer can still have reusable exact segments.
    // Recheck the plane decisions, tags and radiance for this footprint.
    var eligible = 0u;
    let rel = base-probe_minimum(probe_view,false);
    if history && todo!=0u && all(rel>=vec3<i32>(0)) && all(rel<vec3<i32>(size)) {
        let slot = vec3<u32>(rel);
        let cell = slot.x+size.x*(slot.y+size.y*slot.z);
        let status = jobs.pixels[capacity-1u-cell];
        let center = probe_position(probe_view,base,false)+step*0.5;
        eligible = todo & octant_taps(status,p,center);
        if eligible!=0u && steady>1 {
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
    if water_visibility_only(sample.w) && missed==0u {
        publish_visibility(at,sample.xyz,n,visible);
        return;
    }
    resolve_support(at,p,n,axes.w,visible,missed,eligible,local_receiver,record,
                    supported,visible!=(mask.flags & 255u));
}
