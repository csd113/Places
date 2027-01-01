@group(0) @binding(2) var<storage,read> bodies: array<RayBranch>;
@group(0) @binding(3) var<storage,read> actors: array<VisibilityNode>;
@group(0) @binding(4) var<uniform> field: Updates;
@group(0) @binding(5) var<storage,read_write> patches: array<PathTile>;
struct Changes {
    amount: vec4<u32>,
    bounds: array<array<vec4<f32>,2>,32>,
};
@group(0) @binding(6) var<uniform> movement: Changes;

@group(0) @binding(7) var<storage,read> posed_materials: array<vec4<u32>>;
@group(0) @binding(9) var<storage,read> posed_faces: array<VisibilityTriangle>;
@group(0) @binding(8) var<storage,read_write> jobs: Queue;
@group(0) @binding(10) var<storage,read_write> occupied: array<atomic<u32>>;
@group(0) @binding(11) var<storage,read_write> diffuse_history: array<vec2<u32>>;
@group(0) @binding(12) var published: texture_2d<f32>;

// Test the entire cone, from the probe to all possible endpoints,
// against the union of old and new bounds accumulated since submission.
fn clear_of_motion(p: vec3<f32>, center: vec3<f32>, radius: vec3<f32>) -> bool {
    if movement.amount.x==0u {return true;}
    if movement.amount.x>32u {return false;}
    let guard = radius+max(vec3<f32>(0.001),abs(p)*0.00001);
    let delta = center-p;
    let parallel = abs(delta)<vec3<f32>(1.0e-12);
    let inv = 1.0/select(delta,vec3<f32>(1.0),parallel);
    let ray = Ray(p,0.0,delta,1.0);
    for (var i = 0u; i<movement.amount.x; i++) {
        let low = movement.bounds[i][0].xyz-guard;
        let high = movement.bounds[i][1].xyz+guard;
        if ray_box(low,high,ray,inv,parallel,1.0) {return false;}
    }
    return true;
}
// Expand each node by the endpoint box. A segment to any endpoint
// lies inside this swept box. Leaves are classified individually.
// Overflow or an unrepresentable reference requests subdivision.
fn collect_mesh(origin: vec3<f32>, delta: vec3<f32>, radius: vec3<f32>,
                mesh: u32, instance: u32, slot: u32, prior: u32) -> u32 {
    let parallel = abs(delta)<vec3<f32>(1.0e-12);
    let inv = 1.0/select(delta,vec3<f32>(1.0),parallel);
    let header = trace_word(instance,mesh);
    let ray = Ray(origin,0.0,delta,1.0);
    var index = 0u;
    var count = prior;
    while index<header.x {
        let address = mesh+1u+index*2u;
        let a = trace_word(instance,address);
        let b = trace_word(instance,address+1u);
        let low = bitcast<vec3<f32>>(a.xyz)-radius;
        let high = bitcast<vec3<f32>>(b.xyz)+radius;
        let overlap = ray_box(low,high,ray,inv,parallel,1.0);
        if !overlap && a.w==0u {
            if b.w<=index || b.w>header.x {return MAX_FACES+1u;}
            index = b.w;
            continue;
        }
        index++;
        if a.w==0u || !overlap {continue;}
        if b.w>header.z || a.w>header.z-b.w {return MAX_FACES+1u;}
        for (var j = 0u; j<a.w; j++) {
            let address_triangle = mesh+header.y+4u*(b.w+j);
            let row = trace_word(instance,address_triangle);
            let kind = classify(origin,delta,radius,bitcast<vec3<f32>>(row.xyz),
                bitcast<vec3<f32>>(trace_word(instance,address_triangle+1u).xyz),
                bitcast<vec3<f32>>(trace_word(instance,address_triangle+2u).xyz),instance==0u);
            if kind==0u {continue;}
            if kind==2u && row.w==0u && instance==0u {return COMPLETE;}
            if count>=MAX_FACES {return MAX_FACES+1u;}
            if address_triangle>=0x400000u || instance>=1024u {return MAX_FACES+1u;}
            patches[slot].faces[count] = address_triangle|(instance<<22u);
            count++;
        }
    }
    return count;
}

fn collect_bodies(origin: vec3<f32>, mid: vec3<f32>, radius: vec3<f32>,
                  slot: u32, fixed: u32) -> u32 {
    let delta = mid-origin;
    let ray = Ray(origin,0.0,delta,1.0);
    let parallel = abs(delta)<vec3<f32>(1.0e-12);
    let inv = 1.0/select(delta,vec3<f32>(1.0),parallel);
    var count = fixed;
    if count>MAX_FACES {return count;}
    var index = 0u;
    while index<field.view.counts.x {
        let b = bodies[index];
        if !ray_box(b.low-radius,b.high+radius,ray,inv,parallel,1.0) {
            if b.escape<=index || b.escape>field.view.counts.x {return MAX_FACES+1u;}
            index = b.escape;
            continue;
        }
        index++;
        if b.mesh==RAY_INVALID {continue;}
        let p = vec4<f32>(origin,1.0)*b.local;
        let v = vec4<f32>(delta,0.0)*b.local;
        let scale = mat3x3<f32>(abs(b.local[0].xyz),abs(b.local[1].xyz),abs(b.local[2].xyz));
        count = collect_mesh(p,v,radius*scale+0.0001,b.mesh,index,slot,count);
        if count>MAX_FACES {return count;}
    }
    return count;
}

// Pose indices are never retained across refreshes. Even when neither
// the camera nor the rigid geometry moved, use this submission's tree.
fn collect_poses(origin: vec3<f32>, mid: vec3<f32>, radius: vec3<f32>,
                 slot: u32, prefix: u32) -> u32 {
    let delta = mid-origin;
    let ray = Ray(origin,0.0,delta,1.0);
    let parallel = abs(delta)<vec3<f32>(1.0e-12);
    let inv = 1.0/select(delta,vec3<f32>(1.0),parallel);
    var count = 0u;
    var index = 0u;
    while index<field.view.counts.y {
        let node = actors[index];
        if node.escape<=index || node.escape>field.view.counts.y {return prefix|CHECK_POSES;}
        if !ray_box(node.minimum-radius,node.maximum+radius,ray,inv,parallel,1.0) {
            index = node.escape;
            continue;
        }
        index++;
        if node.first>field.view.counts.z || node.count>field.view.counts.z-node.first {return prefix|CHECK_POSES;}
        for (var j=0u; j<node.count; j++) {
            let row = node.first+j;
            let face = posed_faces[row];
            if face.a_solid.w<=0.0 {continue;}
            let kind = classify(origin,delta,radius,face.a_solid.xyz,face.edge0.xyz,face.edge1.xyz,true);
            if kind==0u {continue;}
            let tag = bitcast<u32>(face.edge1.w) & 0x3fffffffu;
            if kind==2u && tag==0u && face.a_solid.w>=0.5 {return prefix|POSE_BLOCKER;}
            if prefix+count>=MAX_FACES {return prefix|(count<<8u)|CHECK_POSES;}
            patches[slot].faces[prefix+count] = row;
            count++;
        }
    }
    return prefix|(count<<8u);
}

fn over_actor(origin: vec3<f32>, mid: vec3<f32>, radius: vec3<f32>) -> bool {
    let delta = mid-origin;
    let ray = Ray(origin,0.0,delta,1.0);
    let parallel = abs(delta)<vec3<f32>(1.0e-12);
    let inv = 1.0/select(delta,vec3<f32>(1.0),parallel);
    var index = 0u;
    while index<field.view.counts.y {
        let node = actors[index];
        if node.escape<=index || node.escape>field.view.counts.y {return true;}
        if ray_box(node.minimum-radius,node.maximum+radius,ray,inv,parallel,1.0) {return true;}
        index = node.escape;
    }
    return false;
}

// Mask both reads and writes of exact endpoint history. Old and new
// rigid bounds invalidate crossings. Rejecting writes at every live
// posed root also prevents reusing a blocker once that root departs.
fn mark_cell(index: u32) {
    let dims = field.view.size_frame.xyz;
    let volume = dims.x*dims.y*dims.z;
    let capacity = arrayLength(&jobs.pixels);
    if index>=volume || volume>capacity {return;}
    let offset = vec3<u32>(index%dims.x,(index/dims.x)%dims.y,index/(dims.x*dims.y));
    let base = probe_minimum(field.view,false)+vec3<i32>(offset);
    let step = probe_step(field.view,false);
    let center = probe_position(field.view,base,false)+step*0.5;
    let margin = max(vec3<f32>(0.001),abs(center)*0.00001);
    let address = capacity-1u-index;
    if movement.amount.x>32u {
        jobs.pixels[address] = vec2<u32>(0u);
        return;
    }
    var allowed = vec2<u32>(0xffffffffu);
    for (var i=0u; i<movement.amount.x; i++) {
        let bounds = movement.bounds[i];
        allowed &= ~possible_paths(bounds[0].xyz,bounds[1].xyz,center,step,margin);
    }
    var actor = 0u;
    while actor<field.view.counts.y {
        let node = actors[actor];
        if node.escape<=actor || node.escape>field.view.counts.y {
            allowed = vec2<u32>(0u);
            break;
        }
        allowed &= ~possible_paths(node.minimum,node.maximum,center,step,margin);
        actor = node.escape;
    }
    jobs.pixels[address] = allowed;
}

// A base covers eight central sites (bit 0) and three pairs of outer
// faces (bits 1..3). A site off the cube on two axes belongs to none.
fn updated_bands(base: vec3<i32>, outer: bool) -> u32 {
    if movement.amount.x!=0u {return 15u;}
    var changed = 0u;
    for (var j=0u; j<field.view.counts.w; j++) {
        let item = field.jobs[j];
        if ((item.w&1)!=0)!=outer {continue;}
        let d = item.xyz-base;
        if any(d<vec3<i32>(-1)) || any(d>vec3<i32>(2)) {continue;}
        let ext = (d<vec3<i32>(0)) | (d>vec3<i32>(1));
        if !any(ext) {changed |= 1u;}
        if ext.x && !ext.y && !ext.z {changed |= 2u;}
        if ext.y && !ext.x && !ext.z {changed |= 4u;}
        if ext.z && !ext.x && !ext.y {changed |= 8u;}
    }
    return changed;
}

// From the cell centre every endpoint is within half a step plus
// the footprint bias. An extended tap reaches 1.5 steps on its axis.
// Reject reuse if any such segment could meet the swept pose bounds.
fn pose_bands(base: vec3<i32>, step: vec3<f32>, outer: bool) -> u32 {
    let sweep = field.view.pose_sweep;
    if sweep[0].w==0.0 {return 0u;}
    let center = probe_position(field.view,base,outer)+step*0.5;
    let guard = max(vec3<f32>(0.001),abs(center)*0.00001);
    let dist = max(sweep[0].xyz-center,center-sweep[1].xyz)-guard;
    let reach = select(1.06,0.78,outer)*step;
    if all(dist<=reach) {return 15u;}
    var mask = 0u;
    if all(dist<=max(reach,step*vec3<f32>(1.5,0.0,0.0))) {mask |= 2u;}
    if all(dist<=max(reach,step*vec3<f32>(0.0,1.5,0.0))) {mask |= 4u;}
    if all(dist<=max(reach,step*vec3<f32>(0.0,0.0,1.5))) {mask |= 8u;}
    return mask;
}

// One cell has the same valid sites for every receiver in every view
// until the next publication. Keep the central cube and its three
// extensions as four bytes. Visibility and weights remain per endpoint.
fn valid_sites(base: vec3<i32>, outer: bool, group: u32, taps: u32) -> u32 {
    let low = probe_minimum(field.view,outer);
    let high = low+probe_size(field.view,outer);
    let extension = vec3<u32>(group)==vec3<u32>(2u,3u,4u);
    var left = taps;
    var valid = 0u;
    while left!=0u {
        let bit = firstTrailingBit(left);
        left &= left-1u;
        let side = vec3<i32>((vec3<u32>(bit)>>vec3<u32>(0u,1u,2u))&vec3<u32>(1u));
        let site = base+side+select(vec3<i32>(0),2*side-1,extension);
        if any(site<low) || any(site>=high) {continue;}
        let tile = probe_tile(field.view,site,outer);
        let tag = textureLoad(published,tile+vec2<i32>(3,0),0);
        if tag.w>0.0 && all(tag.xyz==probe_tag(site)) {valid |= 1u<<bit;}
    }
    return valid;
}

fn mark_support(index: u32) {
    if arrayLength(&diffuse_history)<CELL_CAPACITY || index>=CELL_CAPACITY {return;}
    let fine = fine_domains(field.view);
    let outer = index>=fine;
    let dims = vec3<u32>(probe_size(field.view,outer))+3u;
    let local = index-select(0u,fine,outer);
    if local>=dims.x*dims.y*dims.z {return;}
    let base = domain_origin(field.view,local,outer);
    let step = probe_step(field.view,outer);
    var changed = 0u;
    var affected = 0u;
    if arrayLength(&diffuse_history)>CELL_CAPACITY && field.view.previous[0].w!=0 {
        changed = updated_bands(base,outer);
        affected = changed | pose_bands(base,step,outer);
    }
    var valid = 0u;
    for (var i=0u;i<4u;i++) {
        let band = select(i+1u,0u,i==0u);
        let taps = active_corners(field.view,base,step,band);
        // A newly invalid site can still invalidate a previous answer.
        // Only the original static domain can rule out a dependency.
        if taps==0u {affected &= ~(1u<<i);}
        valid |= valid_sites(base,outer,band,taps)<<(i*8u);
    }
    // A guide can start outside this cell. Check its movement separately.
    let stamp = field.view.size_frame.w<<5u;
    diffuse_history[index] = vec2<u32>(stamp | ((changed&1u)<<4u) | affected,valid);
}

fn refresh_slot(index: u32, requests: bool) {
    if index>=arrayLength(&patches) {return;}
    let claimed = atomicLoad(&patches[index].busy);
    if requests && claimed==0u {return;}
    var k = patches[index].key;
    if claimed!=0u {
        k = patches[index].request;
        patches[index].key = k;
        atomicStore(&patches[index].last,field.view.size_frame.w);
        atomicStore(&patches[index].busy,0u);
    } else {
        if k.w==0 {return;}
        if field.view.size_frame.w-atomicLoad(&patches[index].last)>12u {
            patches[index].key = vec4<i32>(0);
            atomicAnd(&occupied[index>>5u],~(1u<<(index&31u)));
            return;
        }
    }
    // No moving geometry can change the rigid prefix. Strip any
    // departing pose's suffix before reusing the entry.
    if claimed==0u && movement.amount.x==0u && field.view.counts.y==0u {
        let old = patches[index].count;
        if old!=COMPLETE && (old&PREFIX_MASK)<=MAX_FACES && old>PREFIX_MASK {
            patches[index].count = old&PREFIX_MASK;
        }
        return;
    }
    let code = u32(k.w);
    let spacing = probe_step(field.view,(code&8u)!=0u);
    let scale = patch_scale((code>>1u)&3u,code>>22u);
    let center = vec3<f32>(k.xyz)/scale;
    let offset = vec3<i32>((vec3<u32>(code)>>vec3<u32>(4u,10u,16u))&vec3<u32>(63u))-32;
    let base = vec3<i32>(floor(center/spacing-PROBE_CENTER));
    let site = (vec3<f32>(base+offset)+PROBE_CENTER)*spacing;
    // Include rounding of site, position and the reconstructed direction.
    let guard = max(vec3<f32>(0.00005),max(abs(site),abs(center))*0.000001);
    let radius = vec3<f32>(0.5)/scale+guard;
    var count = patches[index].count;
    if claimed!=0u || !clear_of_motion(site,center,radius) {
        // Body motion only changes the suffix. Rebuild the fixed part on
        // first use or when a replacement field takes over this target.
        if claimed!=0u || movement.amount.y!=0u {
            patches[index].fixed_count = collect_mesh(site,center-site,radius,0u,0u,index,0u);
        }
        count = collect_bodies(site,center,radius,index,patches[index].fixed_count);
    }
    if count!=COMPLETE && (count&PREFIX_MASK)<=MAX_FACES {
        count &= PREFIX_MASK;
        if (code>>22u)>=2u {
            count = collect_poses(site,center,radius,index,count);
        } else if over_actor(site,center,radius) {
            count |= CHECK_POSES;
        }
    }
    patches[index].count = count;
}

@compute @workgroup_size(64)
fn refresh(@builtin(global_invocation_id) id: vec3<u32>, @builtin(num_workgroups) grid: vec3<u32>) {
    if grid.y==1u {
        mark_support(id.x);
        // Only touch the 128-byte records owned by a live key or a
        // deferred claim. Expiry, departing poses and motion still see
        // every such record on every refresh, independent of cell count.
        if movement.amount.z!=0u && field.view.previous[1].w>0 {mark_cell(id.x);}
        let base = id.x*8u;
        if base>=arrayLength(&patches) {return;}
        var bits = (atomicLoad(&occupied[base>>5u])>>(base&31u))&255u;
        while bits!=0u {
            let bit = firstTrailingBit(bits);
            bits &= bits-1u;
            refresh_slot(base+bit,false);
        }
        return;
    }
    // Two rows without scratch. Four indirect rows cover the compact
    // list, or the full table once the first overflow claim is published.
    var index = id.x+id.y*grid.x*64u;
    if grid.y==4u {
        let pending = atomicLoad(&jobs.requests.size);
        if pending<=SUPPORT_LIMIT {
            if index>=pending {return;}
            index = jobs.pixels[request_index(arrayLength(&jobs.pixels),index)].x;
        }
    }
    refresh_slot(index,true);
}
