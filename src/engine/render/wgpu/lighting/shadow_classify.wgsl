@group(0) @binding(0) var positions: texture_2d<u32>;
@group(0) @binding(1) var directions: texture_2d<u32>;
@group(0) @binding(2) var<uniform> probe_view: ProbeView;
@group(0) @binding(3) var<storage,read> live_lights: Lights;
@group(0) @binding(4) var shadow_maps: texture_depth_2d_array;
@group(0) @binding(5) var probe_sampler: sampler;
@group(0) @binding(6) var<storage,read_write> saved_shadows: array<ShadowRecord>;

// Wider footprints always need a live query. The classifier never
// performs the comparison samples or certifies a penumbra.
fn penumbra_filter(sample: ShadowReceiver, uv: vec2<f32>, edge: f32, atlas_edge: f32,
                   contact: vec2<f32>, radius: f32) -> vec2<f32> {
    return vec2<f32>(-1.0,0.0);
}

// Fill interleaved scanlines gradually. A missed stripe or an unsupported
// source simply evaluates the complete live lighting path in the fragment.
@compute @workgroup_size(8,8)
fn classify_shadows(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(positions);
    let at = vec2<u32>(id.x,id.y*16u+(probe_view.size_frame.w&15u));
    if any(at>=size) {return;}
    let receiver = textureLoad(positions,vec2<i32>(at),0);
    let n = bitcast<vec3<f32>>(textureLoad(directions,vec2<i32>(at),0).xyz);
    let key = shadow_key(n,probe_view.lamp_version);
    if key==0u {return;}
    let p = bitcast<vec3<f32>>(receiver.xyz);
    var mask: ShadowMask;
    for (var i=0u; i<min(64u,probe_view.fixed_locals); i++) {
        let word = i>>5u;
        let bit = 1u<<(i&31u);
        let light = live_lights.items[i];
        if (light.flags.z&255u)>1u {continue;}
        let emitter = emitter_sample(light,p,live_lights.cabin);
        if emitter.attenuation<=0.0 || dot(n,emitter.incoming)<=0.0 {
            mask.dark[word] |= bit;
            continue;
        }
        if light.flags.x==0u || light.flags.w==2u {continue;}
        let sample = local_shadow(light,p,n,live_lights.counts.z);
        if (updated_faces(probe_view,i)&(1u<<sample.face))!=0u {continue;}
        if sample.linear_z<SHADOW_NEAR || any(abs(sample.uv-0.5)>=vec2<f32>(0.5)) {continue;}
        let footprint = shadow_filter(light,sample,f32(live_lights.counts.z));
        // A nonzero contact correction needs a live segment test.
        if footprint.y==0.0 {
            if footprint.x==1.0 {mask.clear[word]|=bit;}
            if footprint.x==0.0 {mask.dark[word]|=bit;}
        }
    }
    let blend = (receiver.w&BLEND_RECEIVER)!=0u;
    let index = at.x+(at.y+select(0u,size.y,blend))*size.x;
    if index<arrayLength(&saved_shadows) {
        saved_shadows[index] = ShadowRecord(receiver.xyz,key,mask);
    }
}
