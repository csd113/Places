// The atlas prefilter is shared between live shading and the shadow
// classifier. Only a final, unsmoothed 0 or 1 can replace a live query.
struct ShadowMask {
    dark: vec2<u32>,
    clear: vec2<u32>,
};

fn blocker_search(edge: f32) -> f32 {
    return min(5.5, edge * 0.016);
}

// Return the centre result directly. The caller supplies the wider
// filter for the few footprints that still span a penumbra.
fn shadow_filter(light: LiveLight, sample: ShadowReceiver, atlas_edge: f32,
                 spatial: bool, detail: f32) -> vec2<f32> {
    let edge = f32(light.flags.y);
    let lo = vec2<f32>(0.5);
    let hi = vec2<f32>(edge - 0.5);
    let uv = clamp(sample.uv*edge,lo,hi);
    let center = shadow_quad(sample,uv,atlas_edge);
    let search = blocker_search(edge);
    let extent = light.radiance_extent.w/sample.pitch;
    let footprint = min(search,0.6*extent/sample.linear_z);
    // Each pair of corners shares one receiver-plane offset. Issue the
    // independent depth reads together before reducing the blocker gaps.
    var separation = max(max(center.x,center.y),max(center.z,center.w));
    let covered = all(center>vec4<f32>(0.0));
    var blocked = covered;
    // Skip the outer depths when even the widest penumbra would resolve
    // to the same four smoothed contact samples.
    if footprint>=0.5 && search*detail>=0.35 {
        let low = floor(clamp(uv-footprint,lo,hi));
        let high = floor(clamp(uv+footprint,lo,hi));
        let a = vec2<i32>(sample.tile+low);
        let b = vec2<i32>(sample.tile+high);
        let depth = vec4<f32>(
            textureLoad(shadow_maps,a,sample.layer,0),
            textureLoad(shadow_maps,vec2<i32>(b.x,a.y),sample.layer,0),
            textureLoad(shadow_maps,vec2<i32>(a.x,b.y),sample.layer,0),
            textureLoad(shadow_maps,b,sample.layer,0));
        let g0 = sample.gradient*(low+0.5-uv);
        let g1 = sample.gradient*(high+0.5-uv);
        let gaps = min(vec4<f32>(1.0),sample.reference+
            vec4<f32>(g0.x+g0.y,g1.x+g0.y,g0.x+g1.y,g1.x+g1.y))-depth;
        separation = max(separation,max(max(gaps.x,gaps.y),max(gaps.z,gaps.w)));
        blocked = blocked && all(gaps>vec4<f32>(0.0));
    }
    if separation<=0.0 {return vec2<f32>(1.0,0.0);}
    // Opposite sides of an edge must not share even a subpixel penumbra.
    if spatial && !blocked {return vec2<f32>(-1.0,0.0);}
    // Resolve very small gaps continuously across the projected texel.
    // Limit the transition in world units to preserve thin occluders.
    let width = min(0.008,sample.pitch*sample.linear_z)*SHADOW_NEAR/(sample.linear_z*sample.linear_z);
    let midpoint = 1.0-quad_filter(smoothstep(vec4<f32>(0.0),vec4<f32>(width),center),uv);
    let contact = vec2<f32>(midpoint,select(0.0,midpoint,covered));
    if footprint<0.5 || blocked {return contact;}
    // Difference of inverse depths gives the penumbra in texels directly.
    let far = light.direction_far.w;
    let penumbra = extent*separation*(far-SHADOW_NEAR)/(far*SHADOW_NEAR);
    let radius = min(search,0.42*penumbra)*detail;
    if radius<0.35 {return contact;}
    return penumbra_filter(sample,uv,edge,atlas_edge,contact,radius);
}
