struct Indirect {
    energy: vec3<f32>,
    weight: f32,
    age: f32,
    failures: f32,
    valid: f32,
};

// Bits 16..21 store the footprint offset. Bit 23 marks an uncovered
// sample in the blend prepass. Keep bit 22 for the local sampling tier.
const LOCAL_PROBES: u32 = 1u<<22u;
// Close-up geometry can cover many pixels with a single small patch.
// This hint affects list subdivision only, never probe selection.
const DENSE_PATHS: u32 = 1u<<24u;
const EMPTY_HEMISPHERE: u32 = 1u<<25u;
const WATER_RECEIVER: u32 = 1u<<26u;
// With diagnostics off, opaque answers use -1 and forward masks use
// positive values. This reference is resolved after both compute passes.
const SHARED_RECEIVER = -2.0;

// Reject only if every component of every possible facing dot product
// is non-positive. The box includes both tori and all support bands.
fn outside_sites(p: vec3<f32>, n: vec3<f32>) -> bool {
    let behind = select((p < probe_view.sites[0].xyz), (p > probe_view.sites[1].xyz), n > vec3<f32>(0.0));
    return all(behind | (n==vec3<f32>(0.0)));
}

const TRILINEAR = 0u;
const TETRAHEDRAL = 1u;
const BALANCED = 2u;

// Local receivers already use the nearest neighbourhood on both grids.
// Select the same four fine corners for visibility, refinement and forward
// sampling. Structural receivers retain the wider balanced interpolation.
var<private> local_receiver: bool;

fn tetrahedral() -> bool {
    return probe_view.fine_filter==TETRAHEDRAL
        || (probe_view.fine_filter==BALANCED && local_receiver);
}

// Full trilinear lighting evaluates even the diffuse lobe at the wave
// normal. Other tiers precompute that low-frequency term on the surface.
fn water_visibility_only(flags: u32) -> bool {
    return (flags & WATER_RECEIVER)!=0u && probe_view.fine_filter==TRILINEAR;
}

// The path through a tetrahedron visits 000, the largest coordinate,
// all but the smallest coordinate, then 111. A tie contributes zero
// weight on the shared face, so either ordering gives the same answer.
fn fine_taps(candidates: u32, blend: vec3<f32>) -> u32 {
    let bits = candidates & 255u;
    if !tetrahedral() {return bits;}
    let largest = max(blend.x,max(blend.y,blend.z));
    let smallest = min(blend.x,min(blend.y,blend.z));
    let first = select(select(4u,2u,blend.y==largest),1u,blend.x==largest);
    let last = select(select(4u,2u,blend.y==smallest),1u,blend.x==smallest);
    return bits & (129u | (1u<<first) | (128u>>last));
}

fn fine_support(local_only: bool) -> f32 {
    // The fine interpolation reaches full energy at weight 0.014.
    let threshold = select(0.06,0.03,probe_view.fine_filter==BALANCED);
    return select(threshold,0.014,local_only || probe_view.fine_filter==TETRAHEDRAL);
}

// Partition a unit cell along its body diagonal. The barycentric weight
// of a corner is the interval between the largest unset and smallest set
// coordinate. Only four corners have positive weight and the shared face
// is continuous across adjacent tetrahedra. Keep *all* visibility checks
// for each contributor, including the fallback outside the compute pass.
fn fine_weight(blend: vec3<f32>, side: vec3<i32>) -> f32 {
    let upper = side==vec3<i32>(1);
    if tetrahedral() {
        let a = select(blend,vec3<f32>(0.0),upper);
        let b = select(vec3<f32>(1.0),blend,upper);
        return max(0.0,min(b.x,min(b.y,b.z))-max(a.x,max(a.y,a.z)));
    }
    let corner = select(1.0-blend,blend,upper);
    let weight = corner.x*corner.y*corner.z;
    if probe_view.fine_filter==BALANCED {
        // Fade out negligible taps before fetching their visibility planes.
        return weight*smoothstep(0.005,0.015,weight);
    }
    return weight;
}

fn receiver_code(point: vec3<f32>, cell: vec3<i32>) -> u32 {
    let shift = vec3<u32>(cell-vec3<i32>(floor(point/probe_step(probe_view,false)-PROBE_CENTER))+1);
    return (shift.x | (shift.y<<2u) | (shift.z<<4u));
}

// A receiver carries the accepted and uncertain corners in two bytes.
// Preserve the signed offset of the biased footprint so the compute
// shader can recover the same cells even at a cell boundary.
struct ReceiverMask {
    flags: u32,
    support: f32,
};

fn receiver_mask(p: vec3<f32>, normal: vec3<f32>) -> ReceiverMask {
    var mask: ReceiverMask;
    if probe_view.size_frame.x==0u || probe_view.controls.x==1u {return mask;}
    if outside_sites(p,normal) {return ReceiverMask(EMPTY_HEMISPHERE,0.0);}
    if probe_coverage(p,false)<=0.0 {return mask;}
    let step = probe_step(probe_view,false);
    let biased = p+normal*step*0.56;
    let q = biased/step-PROBE_CENTER;
    let base = vec3<i32>(floor(q));
    let candidates = support_taps(base,step,0u,false);
    let blend = fract(q);
    var taps = fine_taps(candidates,blend);
    if taps==0u {return mask;}
    let origin = (vec3<f32>(base)+PROBE_CENTER)*step - p;
    let start = probe_minimum(probe_view,false);
    let size = probe_size(probe_view,false);
    let end = start+size;
    let rem = base % size;
    let first = select(rem,rem+size,rem<vec3<i32>(0));
    let next = select(first+1,vec3<i32>(0),first+1==size);
    let inv_extent = 1.0/vec2<f32>(textureDimensions(irradiance));
    mask.flags = receiver_code(p,base)<<16u;
    while taps!=0u {
        let i=firstTrailingBit(taps);
        taps &= taps-1u;
        let side = vec3<i32>(i32(i&1u),i32((i>>1u)&1u),i32((i>>2u)&1u));
        let cell = base+side;
        let dist = origin+vec3<f32>(side)*step;
        let facing = dot(dist,normal);
        if any(cell<start) || any(cell>=end) || facing<=0.0 {continue;}
        let cosine = facing*inverseSqrt(max(dot(dist,dist),0.0144));
        let weight = fine_weight(blend,side) * (saturate(0.45+0.55*cosine)*smoothstep(0.0,0.2,cosine));
        if weight<0.00001 {continue;}
        let slot = select(first,next,side==vec3<i32>(1));
        let tile = probe_tile_at(size,slot,0);
        if candidates<256u {
            let tag = textureLoad(irradiance,tile+vec2<i32>(3,0),0);
            if tag.w<=0.0 || any(tag.xyz!=probe_tag(cell)) {continue;}
        }
        let delta = -receiver_to_probe(dist);
        let texel = probe_oct(delta)*16.0;
        let uv = (vec2<f32>(tile+PLANE_START)+floor(texel-0.5)+1.0)*inv_extent;
        let nx = textureGather(1,irradiance,probe_sampler,uv);
        let ny = textureGather(2,irradiance,probe_sampler,uv);
        let nz = textureGather(3,irradiance,probe_sampler,uv);
        let result = plane_visibility(nx,ny,nz,delta);
        if result==1.0 {
            mask.flags |= 1u<<i;
            mask.support += weight;
        }
        if result==PROBE_UNCERTAIN {mask.flags |= 256u<<i;}
    }
    return mask;
}

fn near_lighting(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, mask: u32) -> Indirect {
    var result: Indirect;
    let step = probe_step(probe_view,false);
    let size = probe_size(probe_view,false);
    // Move only the interpolation footprint partway toward the lit
    // hemisphere. Adjacent cells can support a moulding that occludes
    // its closest site. Visibility remains tied to the actual surface.
    let biased = point + geometric * step * 0.56;
    let volume = biased / step - PROBE_CENTER;
    let base = vec3<i32>(floor(volume));
    let blend = fract(volume);
    // One signed wrap per footprint. An adjacent cell either advances by
    // one or returns to the beginning of the same toroidal axis.
    let rem = base % size;
    let first = select(rem,rem+size,rem<vec3<i32>(0));
    let next = select(first+1,vec3<i32>(0),first+1==size);
    let base_delta = (vec3<f32>(base) + PROBE_CENTER) * step - point;
    // A set bit has already passed the current cell, tag, hemisphere,
    // weight and visibility tests in the matching receiver pass.
    var bits = mask;
    while bits!=0u {
        let i=firstTrailingBit(bits);
        bits &= bits-1u;
        let side = vec3<i32>(i32(i&1u),i32((i>>1u)&1u),i32((i>>2u)&1u));
        let factor = fine_weight(blend,side);
        let offset = base_delta+vec3<f32>(side)*step;
        let facing = dot(offset,geometric);
        let cosine = facing*inverseSqrt(max(dot(offset,offset),0.0144));
        let slot = select(first,next,side==vec3<i32>(1));
        let tile = probe_tile_at(size,slot,0);
        let red = textureLoad(irradiance,tile+vec2<i32>(0,0),0);
        let green = textureLoad(irradiance,tile+vec2<i32>(1,0),0);
        let blue = textureLoad(irradiance,tile+vec2<i32>(2,0),0);
        let hemisphere = saturate(0.45+0.55*cosine)*smoothstep(0.0,0.2,cosine);
        let weight = factor*hemisphere;
        result.energy += probe_lobe(red,green,blue,normal)*weight;
        result.weight += weight;
        if probe_view.controls.x==5u {
            let tag = textureLoad(irradiance,tile+vec2<i32>(3,0),0);
            result.age += weight*((probe_stamp(probe_view)-tag.w+1024.0)%1024.0);
        }
        if probe_view.controls.x==4u {result.valid += factor;}
    }
    // Diminishing support at a silhouette must not promote a vanishing
    // trilinear contribution to a fully illuminated surface.
    let support = saturate(result.weight/0.014);
    result.energy *= (2.0-support)/max(result.weight,0.014);
    result.age /= max(result.weight,0.0001);
    return result;
}

struct ProbeFootprint {
    step: vec3<f32>,
    low: vec3<i32>,
    size: vec3<i32>,
    limit: vec3<i32>,
    base: vec3<i32>,
    blend: vec3<f32>,
    first: vec3<i32>,
    next: vec3<i32>,
    base_delta: vec3<f32>,
};

fn footprint_at(point: vec3<f32>, geometric: vec3<f32>, outer: bool, reach: f32) -> ProbeFootprint {
    let step = probe_step(probe_view,outer);
    let low = probe_minimum(probe_view,outer);
    let size = probe_size(probe_view,outer);
    let limit = low + size;
    // Move only the interpolation footprint partway toward the lit
    // hemisphere. Adjacent cells can support a moulding that occludes
    // its closest site. Visibility remains tied to the actual surface.
    let biased = point + geometric * step * reach;
    let volume = biased / step - PROBE_CENTER;
    let base = vec3<i32>(floor(volume));
    let blend = fract(volume);
    // One signed wrap per footprint. An adjacent cell either advances by
    // one or returns to the beginning of the same toroidal axis.
    let rem = base % size;
    let first = select(rem,rem+size,rem<vec3<i32>(0));
    let next = select(first+1,vec3<i32>(0),first+1==size);
    let base_delta = (vec3<f32>(base) + PROBE_CENTER) * step - point;
    return ProbeFootprint(step,low,size,limit,base,blend,first,next,base_delta);
}

struct ProbeCorner {
    energy: vec3<f32>,
    weight: f32,
    offset: vec3<f32>,
    valid: f32,
    age: f32,
    failures: f32,
    rejected: u32,
};

fn probe_corner(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, outer: bool,
                grid: ProbeFootprint, i: u32, guide: vec3<f32>, coverage: f32) -> ProbeCorner {
    var value: ProbeCorner;
    let step = grid.step;
    let low = grid.low;
    let size = grid.size;
    let limit = grid.limit;
    let base = grid.base;
    let blend = grid.blend;
    let first = grid.first;
    let next = grid.next;
    let base_delta = grid.base_delta;
    let inv_extent = 1.0 / vec2<f32>(textureDimensions(irradiance));
    let side = vec3<i32>(i32(i&1u),i32((i>>1u)&1u),i32((i>>2u)&1u));
    let group = i>>3u;
    let axis = vec3<u32>(2u,3u,4u)==vec3<u32>(select(group,max(group,4u)-4u,i>=48u));
    let tap = side+select(vec3<i32>(0),2*side-1,axis);
    var cell = base + tap;
    var part = blend;
    var offset = base_delta + vec3<f32>(tap) * step;
    if i>=40u {
        let start = probe_minimum(probe_view,false);
        cell = vec3<i32>(floor(guide)) + tap;
        if any(cell<start) || any(cell>=start+probe_size(probe_view,false)) {return value;}
        offset = probe_position(probe_view,cell,false)-point;
        part = fract(guide);
    } else if any(cell < low) || any(cell >= limit) { return value; }
    let corner = select(1.0-part,part,side==vec3<i32>(1));
    var factor = corner.x * corner.y * corner.z * select(coverage,1.0,i>=40u && i<48u);
    if !outer {factor = fine_weight(part,side);}
    let facing = dot(offset,geometric);
    if facing <= 0.0 || factor < 0.00001 { return value; }
    let cosine = facing*inverseSqrt(max(dot(offset,offset),0.0144));
    let delta = receiver_to_probe(offset);
    var slot = select(first,next,side==vec3<i32>(1));
    if i>=16u {
        let shifted = first + tap;
        slot = select(shifted,shifted+size,shifted<vec3<i32>(0));
        slot = select(slot,slot-size,slot>=size);
    }
    var tile = probe_tile_at(size,slot,select(0,i32(probe_view.outer_size.w),outer));
    if i>=40u {tile = probe_tile(probe_view,cell,false);}
    let tag = textureLoad(irradiance,tile+vec2<i32>(3,0),0);
    if any(tag.xyz!=probe_tag(cell)) {return value;}
    if probe_view.controls.x == 6u {
        value.failures = textureLoad(irradiance,tile+vec2<i32>(4,0),0).y;
    }
    if tag.w <= 0.0 {return value;}
    let hemisphere = saturate(0.45+0.55*cosine)*smoothstep(0.0,0.2,cosine);
    let weight = factor*hemisphere;
    if weight < 0.00001 { return value; }
    var visibility = PROBE_UNCERTAIN;
    if i<8u {
        let texel = probe_oct(-delta)*16.0;
        // Gather at the centre of the selected quad. Only the plane test
        // uses the fractional position, independent of sampler precision.
        let coordinate = (vec2<f32>(tile+PLANE_START) + floor(texel-0.5)+1.0) * inv_extent;
        let nx = textureGather(1,irradiance,probe_sampler,coordinate);
        let ny = textureGather(2,irradiance,probe_sampler,coordinate);
        let nz = textureGather(3,irradiance,probe_sampler,coordinate);
        visibility = plane_visibility(nx,ny,nz,-delta);
        if visibility==0.0 {
            value.rejected = 1u<<i;
            return value;
        }
    }
    if visibility==PROBE_UNCERTAIN {
        let probe = point+offset;
        if !test_probe_path(point,geometric,probe,probe-delta,cell,outer && i<40u) {return value;}
    }
    let red = textureLoad(irradiance,tile+vec2<i32>(0,0),0);
    let green = textureLoad(irradiance,tile+vec2<i32>(1,0),0);
    let blue = textureLoad(irradiance,tile+vec2<i32>(2,0),0);
    value.energy = probe_lobe(red,green,blue,normal)*weight;
    value.weight = weight;
    value.offset = offset*weight;
    if probe_view.controls.x==5u {value.age = weight*((probe_stamp(probe_view)-tag.w+1024.0)%1024.0);}
    if probe_view.controls.x==4u {value.valid = factor;}
    return value;
}

fn accumulate_corner(previous: Indirect, corner: ProbeCorner) -> Indirect {
    var sum = previous;
    sum.energy += corner.energy;
    sum.weight += corner.weight;
    sum.age += corner.age;
    sum.valid += corner.valid;
    return sum;
}

fn finish_support(coarse: Indirect, local: Indirect, missing: f32) -> Indirect {
    var result = coarse;
    // Along a verified distant path prefer the nearby field when it can
    // reach the same receiver. A small cone at a junction can otherwise
    // get all of its directional light from several rooms away.
    if local.weight>0.0 {
        let other = 1.0-missing*smoothstep(0.0,0.025,local.weight);
        result.energy = result.energy*other + missing*local.energy;
        result.weight = result.weight*other + missing*local.weight;
        result.valid = result.valid*other + missing*local.valid;
        result.age = result.age*other + missing*local.age;
    }
    // Diminishing support at a silhouette must not promote a vanishing
    // trilinear contribution to a fully illuminated surface.
    let support = saturate(result.weight/0.014);
    result.energy *= (2.0-support)/max(result.weight,0.014);
    result.age /= max(result.weight,0.0001);
    return result;
}

// Forward water uses its animated shading normal and the unperturbed
// surface for visibility. The fine footprint never needs a guide or an
// extended tap. Keep it separate from the sparse outer-grid search.
fn interpolate_fine(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>) -> Indirect {
    let grid = footprint_at(point,geometric,false,0.56);
    var result: Indirect;
    var taps = fine_taps(support_taps(grid.base,grid.step,0u,false),grid.blend);
    while taps!=0u {
        let i=firstTrailingBit(taps);
        taps &= taps-1u;
        let corner = probe_corner(point,geometric,normal,false,grid,i,vec3<f32>(0.0),1.0);
        result.failures = max(result.failures,corner.failures);
        result = accumulate_corner(result,corner);
    }
    return finish_support(result,Indirect(),0.0);
}

// Only the serial receiver stores this dependency for the next frame.
// Other entry points have no reader and need no history allocation.
var<private> sampled_guide: vec4<i32>;

fn interpolate_outer(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, local_only: bool) -> Indirect {
    var result: Indirect;
    let grid = footprint_at(point,geometric,true,0.28);
    // A narrow opening can fall between all four plane samples. When
    // neither footprint covers the receiver, test rejected neighbours
    // and extend each face by one cell. Every extra path must be clear.
    var guide = vec3<f32>(0.0);
    var missing = 0.0;
    var local: Indirect;
    var rejected = 0u;
    var coverage = 1.0;
    for (var band=0u; band<9u; band++) {
        if band==1u {
            // Small models stop at the first eight outer taps.
            if local_only || result.weight>=0.014 {break;}
            if rejected==0u {continue;}
            coverage = 1.0-smoothstep(0.0,0.014,result.weight);
        }
        if band==2u {
            if result.weight>=0.014 {break;}
            missing = 1.0-smoothstep(0.0,0.014,result.weight);
            coverage = missing/3.0;
        }
        if band==5u {
            if result.weight==0.0 {continue;}
            guide = (point+(2.0/3.0)*guide/result.weight)/probe_step(probe_view,false)-PROBE_CENTER;
            sampled_guide = vec4<i32>(vec3<i32>(floor(guide)),1);
        }
        if band==6u {
            // An overhang can hide both central footprints and all guides.
            let available = result.weight + local.weight;
            if available>=0.014 {break;}
            coverage = (1.0-smoothstep(0.0,0.014,available))/3.0;
            guide = point/probe_step(probe_view,false)+geometric*0.56-PROBE_CENTER;
        }
        var taps = rejected;
        if band>=5u {
            taps = support_taps(vec3<i32>(floor(guide)),probe_step(probe_view,false),band-4u,false)&255u;
        } else if band!=1u {
            taps = support_taps(grid.base,grid.step,band,true)&255u;
        }
        while taps!=0u {
            let i = band*8u+firstTrailingBit(taps);
            taps &= taps-1u;
            let corner = probe_corner(point,geometric,normal,true,grid,i,guide,coverage);
            result.failures = max(result.failures,corner.failures);
            rejected |= corner.rejected;
            if band>=5u {
                local = accumulate_corner(local,corner);
            } else {
                guide += corner.offset;
                result = accumulate_corner(result,corner);
            }
        }
    }
    return finish_support(result,local,missing);
}

fn probe_coverage(point: vec3<f32>, outer: bool) -> f32 {
    let cell = point/probe_step(probe_view,outer) - PROBE_CENTER;
    let limits = probe_view.support[select(0u,1u,outer)];
    let border = min(cell-limits[0].xyz,limits[1].xyz-cell);
    // Leave enough room for the interpolation footprint on either side.
    return smoothstep(0.56,2.0,min(border.x,min(border.y,border.z)));
}
fn outer_lighting(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, local_only: bool) -> Indirect {
    let coverage = probe_coverage(point,true);
    var result: Indirect;
    if coverage>0.0 {
        result = interpolate_outer(point,geometric,normal,local_only);
        result.energy *= coverage;
        result.weight *= coverage;
    }
    return result;
}

fn masked_indirect(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, mask: u32, local_only: bool) -> Indirect {
    local_receiver = local_only;
    var empty: Indirect;
    if probe_view.size_frame.x==0u || probe_view.controls.x==1u || outside_sites(point,geometric) {return empty;}
    let inner = probe_coverage(point,false);

    var fine: Indirect;
    if inner>0.0 {
        if mask < 256u {
            fine = near_lighting(point,geometric,normal,mask);
        } else {
            fine = interpolate_fine(point,geometric,normal);
        }
    }
    // Short circuit only a fully converged blend. A threshold inside the
    // fade interval would cut hard lines across partially occluded surfaces.
    let confidence = smoothstep(0.0,fine_support(local_only),fine.weight);
    if inner >= 1.0 && confidence >= 1.0 {return fine;}
    let coarse = outer_lighting(point,geometric,normal,local_only);
    if inner<=0.0 {return coarse;}
    return blend_support(inner,fine,coarse,confidence);
}

fn blend_support(inner: f32, near: Indirect, coarse: Indirect, confidence: f32) -> Indirect {
    var fine = near;
    let support = smoothstep(0.0,0.03,coarse.weight);
    let use_inner = inner*mix(1.0,confidence,support);
    fine.energy = mix(coarse.energy,fine.energy,use_inner);
    fine.age = mix(coarse.age,fine.age,use_inner);
    fine.valid = mix(coarse.valid,fine.valid,use_inner);
    fine.failures = max(coarse.failures,fine.failures);
    fine.weight = mix(coarse.weight,fine.weight,use_inner);
    return fine;
}

fn indirect_lighting(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>) -> Indirect {
    return masked_indirect(point,geometric,normal,256u,false);
}
