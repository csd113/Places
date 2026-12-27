struct Indirect {
    energy: vec3<f32>,
    weight: f32,
    age: f32,
    failures: f32,
    valid: f32,
};

fn interpolate_level(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, outer: bool, reach: f32) -> Indirect {
    var result: Indirect;
    let step = probe_step(probe_view,outer);
    let low = probe_minimum(probe_view,outer);
    let limit = low + vec3<i32>(probe_view.size_frame.xyz);
    // Move only the interpolation footprint partway toward the lit
    // hemisphere. Adjacent cells can support a moulding that occludes
    // its closest site. Visibility remains tied to the actual surface.
    let biased = point + geometric * step * reach;
    let volume = biased / step - PROBE_CENTER;
    let base = vec3<i32>(floor(volume));
    let blend = fract(volume);
    // One signed wrap per footprint. An adjacent cell either advances by
    // one or returns to the beginning of the same toroidal axis.
    let size = vec3<i32>(probe_view.size_frame.xyz);
    let rem = base % size;
    let first = select(rem,rem+size,rem<vec3<i32>(0));
    let next = select(first+1,vec3<i32>(0),first+1==size);
    let base_delta = (vec3<f32>(base) + PROBE_CENTER) * step - point;
    let inv_extent = 1.0 / vec2<f32>(textureDimensions(irradiance));
    for (var i = 0u; i < 8u; i++) {
        let side = vec3<i32>(i32(i & 1u),i32((i>>1u)&1u),i32(i>>2u));
        let cell = base + side;
        if any(cell < low) || any(cell >= limit) { continue; }
        let corner = select(1.0-blend,blend,side==vec3<i32>(1));
        let factor = corner.x * corner.y * corner.z;
        let offset = base_delta + vec3<f32>(side) * step;
        let facing = dot(offset,geometric);
        if facing <= 0.0 || factor < 0.00001 { continue; }
        let cosine = facing*inverseSqrt(max(dot(offset,offset),0.0144));
        let delta = receiver_to_probe(offset,geometric);
        let slot = select(first,next,side==vec3<i32>(1));
        let tile = probe_tile_at(size,slot,outer);
        let tag = textureLoad(irradiance,tile+vec2<i32>(3,0),0);
        let texel = probe_oct(-delta)*16.0;
        // Gather at the centre of the selected quad. Only the plane test
        // uses the fractional position, independent of sampler precision.
        let coordinate = (vec2<f32>(tile+PLANE_START) + floor(texel-0.5)+1.0) * inv_extent;
        let nx = textureGather(1,irradiance,probe_sampler,coordinate);
        let ny = textureGather(2,irradiance,probe_sampler,coordinate);
        let nz = textureGather(3,irradiance,probe_sampler,coordinate);
        // The tag, four planes and lobe share one tile. Read them together
        // so neither the tag nor the visibility test serializes the loads.
        let red = textureLoad(irradiance,tile+vec2<i32>(0,0),0);
        let green = textureLoad(irradiance,tile+vec2<i32>(1,0),0);
        let blue = textureLoad(irradiance,tile+vec2<i32>(2,0),0);
        if any(tag.xyz!=probe_tag(cell)) {continue;}
        if probe_view.controls.x == 6u {
            result.failures = max(result.failures,textureLoad(irradiance,tile+vec2<i32>(4,0),0).y);
        }
        if tag.w <= 0.0 {continue;}
        let visibility = plane_visibility(nx,ny,nz,-delta,fract(texel-0.5));
        let hemisphere = saturate(0.45+0.55*cosine)*smoothstep(0.0,0.2,cosine);
        let weight = factor*hemisphere*visibility;
        if weight < 0.00001 { continue; }
        result.energy += probe_lobe(red,green,blue,normal)*weight;
        result.weight += weight;
        if probe_view.controls.x==5u {result.age += weight*((probe_stamp(probe_view)-tag.w+1024.0)%1024.0);}
        if probe_view.controls.x==4u {result.valid += factor;}
    }
    // Diminishing support at a silhouette must not promote a vanishing
    // trilinear contribution to a fully illuminated surface.
    let support = saturate(result.weight/0.014);
    result.energy *= (2.0-support)/max(result.weight,0.014);
    result.age /= max(result.weight,0.0001);
    return result;
}

fn indirect_lighting(point: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>) -> Indirect {
    var empty: Indirect;
    if probe_view.size_frame.x==0u || probe_view.controls.x==1u {return empty;}
    let near = point/probe_step(probe_view,false) - PROBE_CENTER - vec3<f32>(probe_view.near_min.xyz);
    let upper = vec3<f32>(probe_view.size_frame.xyz)-1.0-near;
    var border = min(near,upper);
    // The field can terminate at an authored floor, not just at a
    // scrolling boundary. Keep fine samples down to the real ground.
    let fixed = probe_view.near_min.w;
    border.y = min(select(near.y,2.0,(fixed&1)!=0),select(upper.y,2.0,(fixed&2)!=0));
    let edge = min(border.x,min(border.y,border.z));
    let inner = smoothstep(-0.2,1.5,edge);
    if inner <= 0.0 {return interpolate_level(point,geometric,normal,true,0.28);}
    var fine = interpolate_level(point,geometric,normal,false,0.56);
    // Short circuit only a fully converged blend. A threshold inside the
    // fade interval would cut hard lines across partially occluded surfaces.
    let confidence = smoothstep(0.0,0.06,fine.weight);
    if inner >= 1.0 && confidence >= 1.0 {return fine;}
    let coarse = interpolate_level(point,geometric,normal,true,0.28);
    let support = smoothstep(0.0,0.03,coarse.weight);
    let use_inner = inner*mix(1.0,confidence,support);
    fine.energy = mix(coarse.energy,fine.energy,use_inner);
    fine.age = mix(coarse.age,fine.age,use_inner);
    fine.valid = mix(coarse.valid,fine.valid,use_inner);
    fine.failures = max(coarse.failures,fine.failures);
    fine.weight = mix(coarse.weight,fine.weight,use_inner);
    return fine;
}
