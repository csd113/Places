// One filtered raster query per bounce-light pair. Off-volume and nonresident
// lamps retain visibility through the geometry used for the incident ray.
fn probe_shadow(light: LiveLight, point: vec3<f32>, normal: vec3<f32>, wi: vec3<f32>) -> f32 {
    if light.flags.w == 2u { return 1.0; }
    let sun = (light.flags.z & 255u) == 2u;
    let reach = select(distance(point,light.position_range.xyz),128.0,sun);
    if light.flags.x != 0u {
        let edge = f32(light.flags.y);
        var sample: ShadowReceiver;
        if sun {
            let level = sun_level(light,point);
            let texel = 2.0*sun_extent(light,level)/edge;
            let projected = sunlight_projection(light,point,level);
            let far = light.direction_far.w;
            sample = ShadowReceiver(projected.uv,projected.linear_z,projected.layer,
                sun_gradient(light,normal,texel)/far,(projected.linear_z-0.0012-0.015*texel)/far,
                texel,vec2<f32>(0.0));
        } else {
            sample = local_shadow(light,point,normal,sources.counts.z);
            if sample.linear_z<SHADOW_NEAR {return 1.0;}
        }
        if all(abs(sample.uv-0.5)<vec2<f32>(0.5)) && sample.linear_z>0.0 && sample.linear_z<light.direction_far.w {
            let uv = clamp(sample.uv*edge,vec2<f32>(0.5),vec2<f32>(edge-0.5));
            return shadow_visibility(shadow_quad(sample,uv,f32(sources.counts.z)),uv);
        }
    }
    if reach<=0.03 {return 1.0;}
    let obstruction = trace_scene(Ray(point+normal*0.003,0.0001,wi,reach-0.02),updates.view.counts.xyz,0u);
    return select(0.0,obstruction.params.w,obstruction.key.x==RAY_MISS);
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
fn previous_bounce(point: vec3<f32>, surface: Receiver, outer: bool,
                   transmission: ptr<function,f32>, bounce: ptr<function,vec2<f32>>) -> vec3<f32> {
    let normal = surface.geometric;
    let view = updates.view;
    let step = probe_step(view,outer);
    let front = point + normal * 0.06;
    let cell = vec3<i32>(round((front+normal*step*0.39)/step-PROBE_CENTER));
    let minimum = probe_minimum(view,outer);
    if any(cell<minimum) || any(cell>=minimum+probe_size(view,outer)) {return vec3<f32>(0.0);}
    let tile = probe_tile(view,cell,outer);
    let tag = textureLoad(history,tile+vec2<i32>(3,0),0);
    let status = textureLoad(history,tile+vec2<i32>(4,0),0);
    if status.x<=0.0 || tag.w<=0.0 || any(tag.xyz!=probe_tag(cell)) {return vec3<f32>(0.0);}
    let probe = probe_position(view,cell,outer);
    let delta = receiver_to_probe(probe-point);
    if dot(normal,delta) <= 0.0 {return vec3<f32>(0.0);}
    // One short path per later bounce. A single direction from the
    // octahedral map cannot prove connectivity across a junction.
    let reach = length(delta);
    if reach <= 0.0002 {return vec3<f32>(0.0);}
    // A switch changes the neighbour's validity and radiance between
    // passes, but never its world position. If it was previously invalid
    // there is no saved segment and we must trace it now.
    if *transmission<0.0 {
        let ray = Ray(probe,0.0001,-delta/reach,reach-0.00005);
        // Only distance and transmission are needed from the immutable
        // mesh on this segment. Zero denotes an empty cache, negative a
        // verified miss. Re-test all live shapes and subsequent layers.
        var fixed = ray_miss(ray.end);
        let prior = *bounce;
        if prior.x==0.0 {
            fixed=trace_mesh(ray,0u,0u,false);
            if fixed.key.x!=RAY_INVALID {
                *bounce=vec2<f32>(select(fixed.params.x,-1.0,fixed.key.x==RAY_MISS),fixed.params.w);
            }
        } else if prior.x>0.0 {
            fixed=Hit(vec4<f32>(prior.x,0.0,0.0,prior.y),vec4<u32>(0u));
        }
        let hit = trace_with_first(ray,view.counts.xyz,0u,fixed);
        *transmission = select(0.0,hit.params.w,hit.key.x==RAY_MISS);
    }
    if *transmission==0.0 {return vec3<f32>(0.0);}
    let red = textureLoad(history,tile+vec2<i32>(0,0),0);
    let green = textureLoad(history,tile+vec2<i32>(1,0),0);
    let blue = textureLoad(history,tile+vec2<i32>(2,0),0);
    return later_bounce(probe_lobe(red,green,blue,surface.normal))*(*transmission);
}

struct Incident {
    primary: vec3<f32>,
    total: vec3<f32>,
};

fn incident_radiance(surface: Receiver, point: vec3<f32>, outer: bool, reuse: bool,
                     transmission: ptr<function,f32>, bounce: ptr<function,vec2<f32>>) -> Incident {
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
    let albedo = min(surface.albedo,vec3<f32>(0.86));
    let primary = albedo*(direct+aperture);
    var total = primary;
    if reuse {total += albedo*previous_bounce(point,surface,outer,transmission,bounce);}
    return Incident(primary,total);
}
