// One filtered raster query per bounce-light pair. Off-volume and nonresident
// lamps retain visibility through the geometry used for the incident ray.
fn probe_shadow(light: LiveLight, point: vec3<f32>, normal: vec3<f32>, wi: vec3<f32>) -> f32 {
    if light.flags.w == 2u { return 1.0; }
    let sun = (light.flags.z & 255u) == 2u;
    let reach = select(distance(point,light.position_range.xyz),128.0,sun);
    let edge = f32(light.flags.y);
    var texel = 2.0*reach/edge;
    if sun {texel = 2.0*sun_extent(light,sun_level(light,point))/edge;}
    let position = point + normal * min(0.03,0.0015+1.35*texel);
    let projected = shadow_point(light,position);
    if light.flags.x == 0u || any(abs(projected.uv-0.5)>=vec2<f32>(0.5))
        || (sun && (projected.linear_z<=0.0 || projected.linear_z>=light.direction_far.w)) {
        if reach<=0.03 {return 1.0;}
        let obstruction = trace_scene(Ray(point+normal*0.003,0.0001,wi,reach-0.02),updates.view.counts.xyz,0u);
        return select(0.0,obstruction.params.w,obstruction.key.x==RAY_MISS);
    }
    let near = SHADOW_NEAR;
    let far = light.direction_far.w;
    let z = max(near,projected.linear_z-0.0006);
    let reference = select((1.0-near/z)*far/(far-near),z/far,sun);
    let texels = clamp(projected.uv*edge,vec2<f32>(0.5),vec2<f32>(edge-0.5));
    return textureSampleCompareLevel(shadow_maps,depth_sampler,texels/f32(sources.counts.z),projected.layer,reference);
}

fn bounce_light(light: LiveLight, point: vec3<f32>, surface: Receiver) -> vec3<f32> {
    let sample = emitter_sample(light,point,sources.cabin);
    let cosine = dot(surface.normal,sample.incoming);
    if sample.attenuation <= 0.0 || cosine <= 0.0 || dot(surface.geometric,sample.incoming)<=0.0 {
        return vec3<f32>(0.0);
    }
    let visibility = probe_shadow(light,point,surface.geometric,sample.incoming);
    return light.radiance_extent.rgb*(sample.attenuation*cosine*visibility);
}

// One prior, geometrically valid cell gives a stable bounded later bounce.
// Never read from the texture being updated in this dispatch.
fn previous_bounce(point: vec3<f32>, normal: vec3<f32>, outer: bool) -> vec3<f32> {
    let view = updates.view;
    let step = probe_step(view,outer);
    let front = point + normal * 0.06;
    let cell = vec3<i32>(round((front+normal*step*0.39)/step-PROBE_CENTER));
    let minimum = probe_minimum(view,outer);
    if any(cell<minimum) || any(cell>=minimum+vec3<i32>(view.size_frame.xyz)) {return vec3<f32>(0.0);}
    let tile = probe_tile(view,cell,outer);
    let tag = textureLoad(history,tile+vec2<i32>(3,8),0);
    let status = textureLoad(history,tile+vec2<i32>(4,8),0);
    if status.x<=0.0 || tag.w<=0.0 || any(tag.xyz!=probe_tag(cell)) {return vec3<f32>(0.0);}
    let delta = receiver_to_probe(probe_position(view,cell,outer)-point,normal);
    if dot(normal,delta) <= 0.0 {return vec3<f32>(0.0);}
    let lookup = min(vec2<i32>(probe_oct(-delta)*8.0),vec2<i32>(7));
    let nearest = textureLoad(history,tile+lookup,0);
    if probe_clearance(nearest,-delta)<0.95 {return vec3<f32>(0.0);}
    let red = textureLoad(history,tile+vec2<i32>(0,8),0);
    let green = textureLoad(history,tile+vec2<i32>(1,8),0);
    let blue = textureLoad(history,tile+vec2<i32>(2,8),0);
    return later_bounce(probe_lobe(red,green,blue,normal));
}

fn incident_radiance(surface: Receiver, point: vec3<f32>, flags: i32) -> vec3<f32> {
    let view = updates.view;
    let cell = vec3<i32>(floor((point-view.region.xyz)/view.region.w));
    let size = vec3<i32>(view.controls.yzw);
    let inside = all(cell>=vec3<i32>(0)) && all(cell<size);
    let index = u32(cell.x+size.x*(cell.y+size.y*cell.z));
    var direct = vec3<f32>(0.0);
    var aperture = vec3<f32>(0.0);
    for (var word=0u; word<sources.grid.w; word++) {
        var mask = 0xffffffffu;
        if inside {mask = world_membership[index*sources.grid.w+word];}
        while mask!=0u {
            let slot = word*32u+firstTrailingBit(mask);
            mask &= mask-1u;
            if slot>=sources.counts.x {break;}
            let light = sources.items[slot];
            if light.flags.w==0u {continue;}
            // Only electrically linked, powered emitter surfaces radiate into
            // the field. A glowing decorative material is visual only.
            if surface.controller!=RAY_INVALID && (light.flags.w>>2u)==surface.controller+1u {
                aperture = max(aperture,min(surface.emission * light.direction_far.xyz, light.radiance_extent.rgb));
                continue; // Do not illuminate the aperture with its own analytic light.
            }
            direct += bounce_light(light,point,surface);
        }
    }
    for (var i=sources.counts.x;i<sources.counts.y;i++) {
        direct += bounce_light(sources.items[i],point,surface);
    }
    if (flags & 2)==0 {direct += previous_bounce(point,surface.normal,(flags & 1)!=0);}
    return min(surface.albedo,vec3<f32>(0.86))*(direct+aperture);
}
