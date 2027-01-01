@group(0) @binding(0) var positions: texture_2d<u32>;
@group(0) @binding(1) var directions: texture_2d<u32>;
@group(0) @binding(2) var<uniform> probe_view: ProbeView;
@group(0) @binding(3) var<storage,read> live_lights: Lights;
@group(0) @binding(4) var shadow_maps: texture_depth_2d_array;
@group(0) @binding(5) var probe_sampler: sampler;
@group(0) @binding(6) var<storage,read_write> saved_shadows: array<ShadowRecord>;
@group(0) @binding(7) var<storage,read> cluster_bits: array<u32>;
@group(0) @binding(8) var<uniform> projection: mat4x4<f32>;

// Wider footprints always need a live query. The classifier never
// performs the comparison samples or certifies a penumbra.
fn penumbra_filter(sample: ShadowReceiver, uv: vec2<f32>, edge: f32, atlas_edge: f32,
                   contact: vec2<f32>, radius: f32) -> vec2<f32> {
    return vec2<f32>(-1.0,0.0);
}

// Only certify solid footprints. Each pixel still uses its own cluster,
// so a light missing from the anchor's list gets evaluated in the fragment.
fn classify_word(p: vec3<f32>, n: vec3<f32>, moving: bool, base: u32, bits: u32) -> vec4<u32> {
    var remaining = bits & ~probe_view.moving_lights[base>>5u];
    var dark = 0u;
    var clear = 0u;
    var medium = 0xffffffffu;
    var wide = 0xffffffffu;
    while remaining!=0u {
        let lane = firstTrailingBit(remaining);
        remaining &= remaining-1u;
        let i = base+lane;
        if i>=live_lights.counts.x {break;}
        let bit = 1u<<lane;
        let light = live_lights.items[i];
        let kind = light.flags.z&255u;
        // Only certify stationary, fully resident point sources at the
        // exact pixel. Spot cones and cabin portals stay on the live path.
        let point = kind==3u;
        if point {
            if moving || light.flags.x==0u || (light.flags.z>>16u)!=0u {continue;}
        } else if kind>1u {continue;}
        let delta = light.position_range.xyz-p;
        // A block can be wholly behind the receiver plane or outside
        // the lamp's conservative radius. Keep the boundary per pixel.
        let reach = light.position_range.w+light.radiance_extent.w+SHADOW_RADII.z+0.001;
        let distance2 = select(dot(delta,delta),dot(delta.xz,delta.xz),kind==1u);
        if dot(n,delta) < -0.0002 || distance2>reach*reach {
            dark |= bit;
            continue;
        }
        if dot(n,delta)<=0.0 || (!point && aperture_sample(light,delta).attenuation<=0.0) {
            if !moving {dark |= bit;}
            continue;
        }
        if light.flags.x==0u || light.flags.w==2u {continue;}
        let sample = local_shadow(light,p,n,live_lights.counts.z);
        let changed = updated_faces(probe_view,i);
        if (changed&select(1u<<sample.face,63u,moving))!=0u {continue;}
        if sample.linear_z<SHADOW_NEAR || any(abs(sample.uv-0.5)>=vec2<f32>(0.5)) {continue;}
        // A single filter supplies all three masks. Retain the original
        // contact margin even for the closest receivers.
        if moving {
            let span = blocker_search(f32(light.flags.y))*sample.pitch*sample.linear_z;
            let radius = min(span,0.6*light.radiance_extent.w)-0.005;
            if radius<SHADOW_RADII.x {continue;}
            if radius<SHADOW_RADII.y {medium &= ~bit;}
            if radius<SHADOW_RADII.z {wide &= ~bit;}
        }
        let footprint = shadow_filter(light,sample,f32(live_lights.counts.z),moving,1.0);
        if footprint.y==0.0 {
            if footprint.x==1.0 {clear|=bit;}
            if footprint.x==0.0 {dark|=bit;}
        }
    }
    return vec4<u32>(dark,clear,medium,wide);
}

// A still view fills interleaved scanlines gradually. During movement
// each frame replaces the anchors before any fragment reads their masks.
@compute @workgroup_size(8,8)
fn classify_shadows(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(positions);
    let moving = probe_view.previous[1].w==0;
    var at = vec2<u32>(id.x,id.y*16u+(probe_view.size_frame.w&15u));
    if moving {
        if any(id.xy*SHADOW_BLOCK>=size) {return;}
        at = shadow_anchor(id.xy*SHADOW_BLOCK,size);
    }
    if any(at>=size) {return;}
    let receiver = textureLoad(positions,vec2<i32>(at),0);
    let n = bitcast<vec3<f32>>(textureLoad(directions,vec2<i32>(at),0).xyz);
    let blend = (receiver.w&BLEND_RECEIVER)!=0u || receiver.w==0x00800000u;
    let index = shadow_index(at,size,blend,moving);
    if index>=arrayLength(&saved_shadows) || (moving && size.x<6u) {return;}
    let key = shadow_key(n,probe_view.shadow_version);
    if key==0u {
        if moving {saved_shadows[index] = ShadowRecord();}
        return;
    }
    let p = bitcast<vec3<f32>>(receiver.xyz);
    var mask: ShadowMask;
    var medium: vec2<u32>;
    var wide: vec2<u32>;
    let grid = live_lights.grid;
    let offset = cluster_base(projection*vec4<f32>(p,1.0),grid);
    for (var word=0u; word<min(2u,grid.w); word++) {
        let flags = classify_word(p,n,moving,word*32u,cluster_bits[offset+word]);
        mask.dark[word] = flags.x;
        mask.clear[word] = flags.y;
        medium[word] = flags.z;
        wide[word] = flags.w;
    }
    saved_shadows[index] = ShadowRecord(receiver.xyz,key,mask);
    if moving {
        saved_shadows[index+1u] = ShadowRecord(receiver.xyz,key,ShadowMask(mask.dark&medium,mask.clear&medium));
        saved_shadows[index+2u] = ShadowRecord(receiver.xyz,key,ShadowMask(mask.dark&wide,mask.clear&wide));
    }
}
