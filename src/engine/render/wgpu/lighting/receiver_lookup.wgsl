@group(0) @binding(5) var<storage,read> posed_materials: array<vec4<u32>>;
@group(0) @binding(6) var<uniform> probe_view: ProbeView;
@group(0) @binding(7) var receivers: texture_2d<u32>;
@group(0) @binding(8) var answers: texture_storage_2d<rgba16float,write>;
@group(0) @binding(9) var directions: texture_2d<u32>;
// Binding 10 contains the work queue and optional opaque pixel history.
@group(0) @binding(11) var<storage,read_write> patches: array<PathTile>;
@group(0) @binding(12) var irradiance: texture_2d<f32>;
@group(0) @binding(13) var probe_sampler: sampler;

// Octahedral material normal, or zero to reuse the exact geometric normal.
fn material_axis(code: u32) -> vec3<f32> {
    let d = vec2<f32>(f32(code&65535u),f32(code>>16u))*(2.0/65535.0)-1.0;
    let z = 1.0-abs(d.x)-abs(d.y);
    let xy = select(d,(1.0-abs(d.yx))*oct_sign(d),z<0.0);
    return normalize(vec3<f32>(xy,z));
}

const NO_PATH_SLOT = 0xffffffffu;
var<private> dense_paths: bool;

// Trace the actual segment. As in segment_visibility, transforms leave
// its parameter in world metres and transmissive faces do not block it.
fn listed_path(a: vec3<f32>, b: vec3<f32>, slot: u32, count: u32) -> u32 {
    let distance = length(b-a);
    if distance<0.0002 {return PATH_CLEAR;}
    let ray = Ray(a,0.0001,(b-a)/distance,distance-0.00005);
    if !ray_valid(ray) {return PATH_BLOCKED;}
    if count==0u {return PATH_CLEAR;}
    let prefix = count & PREFIX_MASK;
    for (var j=0u; j<prefix; j++) {
        let item = patches[slot].faces[j];
        let row = item & 0x003fffffu;
        let id = item>>22u;
        let face = trace_word(id,row);
        if face.w==1u {continue;}
        var local_ray = ray;
        var mesh = 0u;
        if id>0u {
            let pose = bodies[id-1u];
            local_ray.origin = vec4<f32>(ray.origin,1.0)*pose.local;
            local_ray.direction = vec4<f32>(ray.direction,0.0)*pose.local;
            mesh = pose.mesh;
        }
        let origin = bitcast<vec3<f32>>(face.xyz);
        let edge0 = bitcast<vec3<f32>>(trace_word(id,row+1u).xyz);
        let edge1 = bitcast<vec3<f32>>(trace_word(id,row+2u).xyz);
        let tvw = ray_triangle(local_ray,origin,edge0,edge1,ray.end);
        if tvw.x>0.0 && ray_transmission(id,mesh,face.w,tvw.yz,1.0)<=0.05 {
            if ambiguous_hit(ray,tvw) {return PATH_UNKNOWN;}
            return PATH_BLOCKED;
        }
    }
    let posed = (count>>8u) & 255u;
    if PRIMARY_LOOKUP && posed!=0u {return PATH_UNKNOWN;}
    for (var j=0u; !PRIMARY_LOOKUP && j<posed; j++) {
        let face = posed_faces[patches[slot].faces[prefix+j]];
        let tvw = ray_triangle(ray,face.a_solid.xyz,face.edge0.xyz,face.edge1.xyz,ray.end);
        if tvw.x>0.0 {
            let tag = bitcast<u32>(face.edge1.w) & 0x3fffffffu;
            if ray_transmission(RAY_POSE,0u,tag,tvw.yz,face.a_solid.w)<=0.05 {
                if ambiguous_hit(ray,tvw) {return PATH_UNKNOWN;}
                return PATH_BLOCKED;
            }
        }
    }
    if (count & CHECK_POSES)!=0u {
        let hit = trace_poses(ray,probe_view.counts.xyz,0u,0u,true,ray_miss(ray.end));
        if hit.key.x!=RAY_MISS {return PATH_BLOCKED;}
    }
    return PATH_CLEAR;
}

fn path_slot(point: vec3<f32>, n: vec3<f32>, cell: vec3<i32>, outer: bool) -> u32 {
    // Secondary views have one dummy slot. Large coordinates cannot use
    // the fixed-point keys. Neither case changes the visibility criterion.
    let slots = arrayLength(&patches);
    if slots<=1u || !all(abs(point)<vec3<f32>(16000.0)) {return NO_PATH_SLOT;}
    // A sloping face can cross many thin cells in one pixel row.
    // Use the ordinary 3D subdivision unless it is axis-aligned.
    let axis = select(select(select(3u,2u,abs(n.z)>0.9999999),1u,abs(n.y)>0.9999999),0u,abs(n.x)>0.9999999);
    for (var level=select(0u,2u,dense_paths); level<4u; level++) {
        var refine = false;
        let key = patch_key(point,cell,probe_step(probe_view,outer),axis,level,outer);
        if key.w==0 {break;}
        let h = patch_hash(key);
        let stamp = probe_view.size_frame.w;
        // On a turn both views can occupy the table until old entries
        // expire. Probe farther only on collision. The odd stride visits
        // distinct slots of the power-of-two table.
        let stride = (h>>15u) | 1u;
        for (var j=0u; j<16u; j++) {
            let index = ((h>>1u)+j*stride) & (slots-1u);
            let k = patches[index].key;
            if all(k==key) {
                if atomicLoad(&patches[index].last)!=stamp {
                    atomicStore(&patches[index].last,stamp);
                }
                let count = patches[index].count;
                if count==COMPLETE || (count & PREFIX_MASK)<=MAX_FACES {
                    return index;
                }
                refine = true;
                break;
            }
            if k.w==0 {
                let claim = atomicCompareExchangeWeak(&patches[index].busy,0u,h);
                if claim.exchanged {
                    patches[index].request = key;
                    if PRIMARY_LOOKUP {
                        // Reuse the extension queue before refinement.
                        // One invocation per successful claim publishes
                        // the list of indices for the second refresh.
                        let dims = textureDimensions(receivers);
                        let area = dims.x*dims.y;
                        if arrayLength(&jobs.pixels)>area {
                            let slot = atomicAdd(&jobs.requests,1u);
                            if slot<SUPPORT_LIMIT {
                                jobs.pixels[request_index(arrayLength(&jobs.pixels),slot)] = vec2<u32>(index,0u);
                            }
                        }
                    }
                    break;
                }
                if claim.old_value==h {break;}
            }
        }
        if !refine {break;}
    }
    return NO_PATH_SLOT;
}

fn addressed_path(point: vec3<f32>, n: vec3<f32>, a: vec3<f32>, b: vec3<f32>,
                  cell: vec3<i32>, outer: bool) -> u32 {
    let index = path_slot(point,n,cell,outer);
    if index==NO_PATH_SLOT {return PATH_UNKNOWN;}
    let count = patches[index].count;
    if (count & POSE_BLOCKER)!=0u {return PATH_BLOCKED;}
    return listed_path(a,b,index,count);
}

fn test_probe_path(point: vec3<f32>, n: vec3<f32>, a: vec3<f32>, b: vec3<f32>,
                   cell: vec3<i32>, outer: bool) -> bool {
    let path = addressed_path(point,n,a,b,cell,outer);
    if path==PATH_UNKNOWN {return segment_visibility(a,b,probe_view.counts.xyz,0u)>0.0;}
    return path==PATH_CLEAR;
}
