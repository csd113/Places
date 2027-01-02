// Same tiles, plane atlas and first-order RGB basis as world diffuse.
// Each group writes three anchors for one draw, shared across all views.
@group(0) @binding(0) var<uniform> view: ProbeView;
@group(0) @binding(1) var field: texture_2d<f32>;
@group(0) @binding(2) var probe_sampler: sampler;
@group(0) @binding(3) var<storage,read> entities: array<EntityReceiver>;
@group(0) @binding(4) var<storage,read_write> lighting: array<EntityLight>;
@group(0) @binding(5) var<storage,read> sources: Lights;
@group(0) @binding(6) var<storage,read> world_membership: array<u32>;
@group(0) @binding(7) var shadow_maps: texture_depth_2d_array;

fn consider_light(key: ptr<function,DominantLight>, slot: u32, p: vec3<f32>) {
    let light = sources.items[slot];
    // Never infer a clear path from proximity. Unavailable or pending depth
    // leaves the receiver on the blocker-tested diffuse field alone.
    if light.flags.x==0u || light.flags.w==0u {return;}
    let lamp = emitter_sample(light,p,sources.cabin);
    if lamp.attenuation<=0.0 {return;}
    let tap = local_shadow(light,p,lamp.incoming,sources.counts.z);
    if tap.layer<0 || tap.linear_z<SHADOW_NEAR || tap.linear_z>=light.direction_far.w
        || any(abs(tap.uv-0.5)>=vec2<f32>(0.5)) {return;}
    let edge = f32(light.flags.y);
    let uv = clamp(tap.uv*edge,vec2<f32>(0.5),vec2<f32>(edge-0.5));
    let visibility = shadow_visibility(shadow_quad(tap,uv,f32(sources.counts.z)),uv);
    let rgb = light.radiance_extent.rgb*(lamp.attenuation*visibility);
    // The strongest visible channel sets the budget. Weight unit colours
    // by the cube of their score so similar lights trade places smoothly.
    let score = max(rgb.r,max(rgb.g,rgb.b));
    let squared = score*score;
    let axis = lamp.incoming*squared;
    let offset = light.position_range.xyz-p;
    (*key).inverse_distance += squared*score*inverseSqrt(max(0.01,dot(offset,offset)));
    (*key).peak = max((*key).peak,score);
    (*key).weight += squared*score;
    (*key).incident += vec4<f32>(lamp.incoming, lamp.extent)*(squared*score);
    (*key).red += axis*rgb.r;
    (*key).green += axis*rgb.g;
    (*key).blue += axis*rgb.b;
}

fn dominant_light(p: vec3<f32>) -> DominantLight {
    var key: DominantLight;
    // Use the existing off-camera world list. Never scan the scene outside
    // the grid. The short unclustered tail contains at most four attachments.
    if view.clustered!=0u {
        if view.region.w<=0.0 {return key;}
        let cell = vec3<i32>(floor((p-view.region.xyz)/view.region.w));
        let size = vec3<i32>(view.controls.yzw);
        if any(cell<vec3<i32>(0)) || any(cell>=size) {return key;}
        let index = u32(cell.x+size.x*(cell.y+size.y*cell.z));
        let words = (view.clustered+31u)/32u;
        for (var word=0u; word<words; word++) {
            var mask = world_membership[index*words+word];
            while mask!=0u {
                consider_light(&key,word*32u+firstTrailingBit(mask),p);
                mask &= mask-1u;
            }
        }
    }
    for (var slot=view.clustered; slot<sources.counts.x; slot++) {
        consider_light(&key,slot,p);
    }
    if key.weight==0.0 {key.inverse_distance = -1.0;}
    return key;
}

// Use the probe's signed first moment for both the horizontal and vertical
// gradient. Only the isotropic remainder needs an upward hemisphere bias.
fn entity_band(probe: vec4<f32>, primary: vec3<f32>, share: f32) -> vec4<f32> {
    let fill = probe.x*mix(1.8,1.25,share);
    let slope = probe.yzw*mix(2.35,1.65,share);
    let up = max(0.0,0.32*fill-length(slope))*(1.0-share);
    return vec4<f32>(fill,slope+vec3<f32>(0.0,up,0.0)+primary);
}

struct Bands {
    r: vec4<f32>, g: vec4<f32>, b: vec4<f32>, weight: f32,
};

fn gather_entity(p: vec3<f32>, outer: bool) -> Bands {
    var result: Bands;
    let size = probe_size(view,outer);
    let low = probe_minimum(view,outer);
    let q = p/probe_step(view,outer)-PROBE_CENTER;
    let base = vec3<i32>(floor(q));
    let t = fract(q);
    let extent = vec2<f32>(textureDimensions(field));
    for (var i=0; i<8; i++) {
        let side = vec3<i32>(i&1,(i>>1)&1,(i>>2)&1);
        let cell = base+side;
        if any(cell<low) || any(cell>=low+size) {continue;}
        let tile = probe_tile(view,cell,outer);
        let tag = textureLoad(field,tile+vec2<i32>(3,0),0);
        if tag.w<=0.0 || any(tag.xyz!=probe_tag(cell)) {continue;}
        let axes = select(1.0-t,t,side==vec3<i32>(1));
        var weight = axes.x*axes.y*axes.z;
        let d = p-probe_position(view,cell,outer);
        if dot(d,d)>0.000001 {
            // Fade contributions near the first blocker. Ambiguous corners
            // lose weight instead of falling back to a segment trace.
            let uv = (vec2<f32>(tile+PLANE_START)+floor(probe_oct(d)*16.0-0.5)+1.0)/extent;
            let x = textureGather(1,field,probe_sampler,uv);
            let y = textureGather(2,field,probe_sampler,uv);
            let z = textureGather(3,field,probe_sampler,uv);
            let margin = (1.0-x*d.x-y*d.y-z*d.z)*inverseSqrt(max(x*x+y*y+z*z,vec4<f32>(0.00001)));
            weight *= smoothstep(-0.002,0.055,min(min(margin.x,margin.y),min(margin.z,margin.w)));
        }
        result.r += weight*textureLoad(field,tile,0);
        result.g += weight*textureLoad(field,tile+vec2<i32>(1,0),0);
        result.b += weight*textureLoad(field,tile+vec2<i32>(2,0),0);
        result.weight += weight;
    }
    return result;
}

// Reduce all three visible samples, favouring the torso. A short
// resultant means the lamps disagree. Avoid selecting a winner by ID.
var<workgroup> shadow_keys: array<DominantLight,3>;
var<workgroup> bounce: vec3<f32>;

fn shadow_light(index: u32, rigid: bool) {
    var incident = vec4<f32>(0.0);
    var colours = mat3x3<f32>();
    var power = 0.0;
    var inverse_distance = 0.0;
    for (var i=0u; i<3u; i++) {
        let k = shadow_keys[i];
        let intensity = select(0.25,0.5,i==1u)*k.peak/(0.12+k.peak);
        let weight = intensity/max(1e-12,k.weight);
        incident += k.incident*weight;
        colours += mat3x3<f32>(k.red,k.green,k.blue)*weight;
        power += intensity;
        inverse_distance += max(0.0,k.inverse_distance)*weight;
    }
    let strength = length(incident.xyz);
    let axis = incident.xyz/max(strength,1e-6);
    let hue = max(axis*colours,vec3<f32>(0.0));
    let agreement = smoothstep(0.35,0.95,strength/max(power,1e-6));
    var fraction = hue/max(0.001,max(hue.r,max(hue.g,hue.b)));
    if rigid {
        // The receiver stores one ambient fraction. In a warm room the
        // bounce can be considerably warmer than the lamp. Estimate the
        // relative direct share of each channel from the middle probe.
        // Keep the original mask for saturated keys with unrelated fill.
        let luma = vec3<f32>(0.2126,0.7152,0.0722);
        let diffuse = dot(bounce,luma);
        let broadband = smoothstep(0.3,0.8,min(fraction.r,min(fraction.g,fraction.b)));
        let primary = hue / max(0.001,dot(hue,luma));
        let fill = bounce / max(0.001,diffuse);
        let ratio = 2.0*primary / max(vec3<f32>(0.001),primary+fill);
        fraction = mix(fraction,clamp(ratio,vec3<f32>(0.7),vec3<f32>(1.3)),
                       broadband*smoothstep(0.0,0.01,diffuse));
    }
    lighting[index].direction = vec4<f32>(axis,incident.w/max(power,1e-6));
    lighting[index].span.z = inverse_distance*agreement/max(power,1e-6);
    lighting[index].blocked = vec4<f32>(fraction,agreement*smoothstep(0.02,0.68,power));
}

@compute @workgroup_size(3)
fn gather(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) anchor: u32) {
    let actor = entities[group.x];
    let index = actor.index & 0x7fffffffu;
    if anchor==0u {lighting[index].span = actor.span;}
    let h = mix(actor.span.x,actor.span.y,f32(anchor)*0.5);
    let p = vec3<f32>(actor.centre.x,h,actor.centre.z);
    var fine: Bands;
    var coarse: Bands;
    var blend = 0.0;
    if view.size_frame.x>0u && view.controls.x!=1u {
        fine = gather_entity(p,false);
        let cell = p/probe_step(view,false)-PROBE_CENTER;
        let border = min(cell-view.support[0][0].xyz,view.support[0][1].xyz-cell);
        blend = smoothstep(0.56,2.0,min(border.x,min(border.y,border.z)))*smoothstep(0.0,0.18,fine.weight);
        if blend<1.0 {coarse = gather_entity(p,true);}
    }
    var key = lighting[index].dominant[anchor];
    if (actor.index & 0x80000000u)!=0u || key.inverse_distance==0.0 {
        key = dominant_light(p);
        lighting[index].dominant[anchor] = key;
    }
    let near = blend/max(fine.weight,0.08);
    let far = (1.0-blend)/max(coarse.weight,0.08);
    let r = fine.r*near+coarse.r*far;
    let g = fine.g*near+coarse.g*far;
    let b = fine.b*near+coarse.b*far;
    // Fade with the very same plane-tested support as the diffuse field.
    // Give back the old exposure compensation as the primary term takes over.
    let peak = key.peak*(fine.weight*near+coarse.weight*far);
    // Compress intense near-field glows with a common scale to preserve hue.
    let scale = 0.9*peak/((1.0+0.35*peak)*max(key.weight,1e-12));
    let share = peak/max(peak+max(r.x,max(g.x,b.x)),0.0001);
    let offset = anchor*3u;
    lighting[index].bands[offset] = entity_band(r,scale*key.red,share);
    lighting[index].bands[offset+1u] = entity_band(g,scale*key.green,share);
    lighting[index].bands[offset+2u] = entity_band(b,scale*key.blue,share);
    shadow_keys[anchor] = key;
    if anchor==1u {bounce = max(vec3<f32>(r.x,g.x,b.x),vec3<f32>(0.0));}
    workgroupBarrier();
    if anchor==0u { shadow_light(index,actor.detailed==2u); }
}
