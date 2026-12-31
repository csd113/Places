@group(0) @binding(5) var<storage,read> posed_materials: array<vec4<u32>>;
@group(0) @binding(6) var<uniform> probe_view: ProbeView;
@group(0) @binding(7) var receivers: texture_2d<u32>;
@group(0) @binding(8) var answers: texture_storage_2d<rgba16float,write>;
@group(0) @binding(9) var directions: texture_2d<u32>;
// Binding 10 contains the work queue and optional opaque pixel history.
@group(0) @binding(11) var<storage,read_write> patches: array<PathTile>;
@group(0) @binding(12) var<storage,read_write> occupied: array<atomic<u32>>;
@group(0) @binding(13) var irradiance: texture_2d<f32>;
@group(0) @binding(14) var probe_sampler: sampler;

// Octahedral material normal, or zero to reuse the exact geometric normal.
fn material_axis(code: u32) -> vec3<f32> {
    let d = vec2<f32>(f32(code&65535u),f32(code>>16u))*(2.0/65535.0)-1.0;
    let z = 1.0-abs(d.x)-abs(d.y);
    let xy = select(d,(1.0-abs(d.yx))*oct_sign(d),z<0.0);
    return normalize(vec3<f32>(xy,z));
}

override transient_view: bool = false;

// Optional main-eye storage. Per-cell invalidation masks precede the
// two words for each opaque pixel. Neither array is a work queue.
@group(0) @binding(15) var<storage,read_write> diffuse_history: array<vec2<u32>>;

// Main opaque endpoints already live in the job buffer. An optional
// mirror record also holds its own position and sampling flags.
fn energy_slot(at: vec2<i32>, flags: u32) -> u32 {
    if transient_view || probe_view.previous[0].w==0 || (flags&BLEND_RECEIVER)!=0u {return 0u;}
    let size = textureDimensions(receivers);
    let area = size.x*size.y;
    let offset = u32(at.x)+u32(at.y)*size.x;
    let count = arrayLength(&diffuse_history);
    let eye = has_history(arrayLength(&jobs.pixels),area);
    if count<CELL_CAPACITY+select(4u,2u,eye)*area {return 0u;}
    if eye {return CELL_CAPACITY+offset*2u;}
    return count-4u*(area-offset);
}

fn support_cell(base: vec3<i32>, outer: bool) -> u32 {
    let low = probe_minimum(probe_view,outer)-2;
    let size = probe_size(probe_view,outer)+3;
    let d = base-low;
    if any(d<vec3<i32>(0)) || any(d>=size) {return CELL_CAPACITY;}
    let index = u32(d.x + size.x*(d.y+size.y*d.z));
    return index+select(0u,fine_domains(probe_view),outer);
}

// A view without the optional cell table, including a first view or
// diagnostic, verifies the tags at each tap. Never accept a wrapped stamp.
fn support_taps(base: vec3<i32>, step: vec3<f32>, group: u32, outer: bool) -> u32 {
    let frame = probe_view.size_frame.w;
    if arrayLength(&diffuse_history)>CELL_CAPACITY && probe_view.controls.x==0u && probe_view.previous[1].w>=0 &&
            frame!=0u && frame<=0x07ffffffu {
        let index = support_cell(base,outer);
        if index<CELL_CAPACITY {
            let entry = diffuse_history[index];
            if (entry.x>>5u)==frame {
                let shift = (max(1u,group)-1u)*8u;
                return 256u | ((entry.y>>shift)&255u);
            }
        }
    }
    return active_corners(probe_view,base,step,group);
}

// The answer texture already stores half-float irradiance. Its fourth
// component is always -1 in this mode, leaving 16 bits for the guide.
// Zero means fine only, one means no guide, two and up encode a cell.
fn save_energy(slot: u32, value: vec3<f32>, material: u32, guide: u32) {
    diffuse_history[slot] = vec2<u32>(probe_view.size_frame.w,material);
    let blue = pack2x16float(vec2<f32>(value.z,0.0));
    diffuse_history[slot+1u] = vec2<u32>(pack2x16float(value.xy),blue | (guide<<16u));
}

// The main blend target can follow the opaque history with exact keys
// and fine visibility only. The fragment still shades the current waves.
fn water_record(at: vec2<i32>, n: vec3<f32>) -> u32 {
    let size = textureDimensions(receivers);
    let area = size.x*size.y;
    if transient_view || probe_view.previous[0].w==0 || probe_view.controls.x!=0u ||
            arrayLength(&diffuse_history)<CELL_CAPACITY+5u*area || exact_axis(n)==0u {return 0u;}
    return CELL_CAPACITY + 2u*area + 3u*(u32(at.x)+u32(at.y)*size.x);
}

fn publish_visibility(at: vec2<i32>, point: vec3<u32>, n: vec3<f32>, mask: u32) {
    let offset = water_record(at,n);
    if offset!=0u {
        diffuse_history[offset] = point.xy;
        diffuse_history[offset+1u] = vec2<u32>(point.z,exact_axis(n)<<8u | mask);
        diffuse_history[offset+2u].x = probe_view.size_frame.w;
    }
    textureStore(answers,at,vec4<f32>(0.0,0.0,0.0,f32(mask+1u)));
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
        if tvw.x>0.0 {
            // The primary pass can settle plain opaque and transmissive
            // triangles without carrying the alpha sampler in every lane.
            if PRIMARY_LOOKUP {
                if face.w==1u {continue;}
                if face.w!=0u {return PATH_UNKNOWN;}
            } else if ray_transmission(id,mesh,face.w,tvw.yz,1.0)>0.05 {continue;}
            if ambiguous_hit(ray,tvw) {return PATH_UNKNOWN;}
            return PATH_BLOCKED;
        }
    }
    let posed = (count>>8u) & 255u;
    if PRIMARY_LOOKUP && (posed!=0u || (count&CHECK_POSES)!=0u) {return PATH_UNKNOWN;}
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
    if !PRIMARY_LOOKUP && (count & CHECK_POSES)!=0u {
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
                    // Refinement and transparent claims survive until the
                    // next frame. Include them even without compact scratch.
                    atomicOr(&occupied[index>>5u],1u<<(index&31u));
                    if PRIMARY_LOOKUP {
                        // Reuse the extension queue before refinement.
                        // One invocation per successful claim publishes
                        // the list of indices for the second refresh.
                        let dims = textureDimensions(receivers);
                        let area = dims.x*dims.y;
                        if has_history(arrayLength(&jobs.pixels),area) {
                            let slot = atomicAdd(&jobs.requests.size,1u);
                            if slot==0u {
                                jobs.requests.height = 4u;
                                jobs.requests.depth = 1u;
                            }
                            if slot<SUPPORT_LIMIT {
                                if (slot&255u)==0u {
                                    atomicMax(&jobs.requests.width,(slot>>8u)+1u);
                                }
                                jobs.pixels[request_index(arrayLength(&jobs.pixels),slot)] = vec2<u32>(index,0u);
                            } else if slot==SUPPORT_LIMIT {
                                atomicMax(&jobs.requests.width,slots>>8u);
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
