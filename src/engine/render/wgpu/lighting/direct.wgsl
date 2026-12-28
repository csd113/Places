@group(4) @binding(10) var<storage, read> live_lights: Lights;
@group(4) @binding(11) var<storage, read> cluster_bits: array<u32>;
@group(4) @binding(12) var shadow_maps: texture_depth_2d_array;

struct Direct {
    diffuse: vec3<f32>,
    specular: vec3<f32>,
    visibility: vec2<f32>,
    focused: vec3<f32>,
    water: u32,
    ultraviolet: f32,
};

// Evaluate receiver-plane depth at each texel centre. A constant world bias
// either detaches feet or stripes a slope at this grazing angle.
fn directional_sample(light: LiveLight, position: vec3<f32>, n: vec3<f32>, level: u32) -> f32 {
    let sample = sunlight_projection(light,position,level);
    let edge = f32(light.flags.y);
    let texel = 2.0*sun_extent(light,level)/edge;
    let uv = sample.uv*edge - 0.5;
    let corner = floor(uv);
    let t = uv-corner;
    let gradient = sun_gradient(light,n,texel);
    let far = light.direction_far.w;
    let origin = sample.linear_z-0.0012-0.015*texel;
    // A continuous disc footprint avoids rounding each tap to a new texel
    // as a caster moves. Estimate the angular penumbra over that same disc,
    // preserving contact near the blocker and softening the far silhouette.
    var linear = 0.0;
    var weights = 0.0;
    var occlusion = 0.0;
    var gap = 0.0;
    for (var i=0u;i<16u;i++) {
        let offset = vec2<f32>(f32(i&3u),f32(i>>2u))-1.0;
        let pixel = clamp(corner+offset, vec2<f32>(0.0),vec2<f32>(edge-1.0));
        let depth = textureLoad(shadow_maps,vec2<i32>(pixel),sample.layer,0)*far;
        let delta = offset-t;
        let ramp = max(vec2<f32>(0.0),1.0-abs(delta));
        let disc = max(0.0,1.0-dot(delta,delta)*0.25);
        let weight = disc*disc;
        let separation = origin+dot(pixel-uv,gradient)-depth;
        weights += weight;
        if separation>0.0 {
            let cover = smoothstep(0.0,min(texel,0.008),separation);
            linear += ramp.x*ramp.y*cover;
            occlusion += weight*cover;
            gap += weight*cover*separation;
        }
    }
    let radius = gap*light.radiance_extent.w/max(texel*occlusion,0.0001);
    let wide = mix(0.28,1.0,smoothstep(0.0,1.2,radius));
    return saturate(1.0-mix(linear,occlusion/weights,wide));
}

fn sun_visibility(light: LiveLight, position: vec3<f32>, normal: vec3<f32>) -> f32 {
    let level = sun_level(light,position);
    let sample = sunlight_projection(light,position,level);
    let border = abs(sun_plane(light,position))/sun_coverage(light,level);
    let radius = max(border.x,border.y);
    if radius >= 1.0 || sample.linear_z <= 0.0 || sample.linear_z >= light.direction_far.w {
        return -1.0;
    }
    let result = directional_sample(light,position,normal,level);
    if level==2u || radius<0.84 {return result;}
    let next = directional_sample(light,position,normal,level+1u);
    return mix(result,next,smoothstep(0.84,0.96,radius));
}

// Each quality step adds a complete, balanced set of four samples.
fn filter_cross(sample: ShadowReceiver, uv: vec2<f32>, axis: vec2<f32>, limit: vec2<f32>, atlas_edge: f32) -> f32 {
    let perpendicular = vec2<f32>(-axis.y,axis.x);
    let a = clamp(uv+axis,limit.xx,limit.yy);
    let b = clamp(uv+perpendicular,limit.xx,limit.yy);
    let c = clamp(uv-axis,limit.xx,limit.yy);
    let d = clamp(uv-perpendicular,limit.xx,limit.yy);
    let g = sample.gradient;
    let origin = sample.reference-0.7*dot(abs(g),vec2<f32>(1.0));
    let reference = min(vec4<f32>(1.0),origin+vec4<f32>(dot(g,a-uv),dot(g,b-uv),dot(g,c-uv),dot(g,d-uv)));
    return textureSampleCompareLevel(shadow_maps,flashlight_sampler,(sample.tile+a)/atlas_edge,sample.layer,reference.x)
        + textureSampleCompareLevel(shadow_maps,flashlight_sampler,(sample.tile+b)/atlas_edge,sample.layer,reference.y)
        + textureSampleCompareLevel(shadow_maps,flashlight_sampler,(sample.tile+c)/atlas_edge,sample.layer,reference.z)
        + textureSampleCompareLevel(shadow_maps,flashlight_sampler,(sample.tile+d)/atlas_edge,sample.layer,reference.w);
}

// x is the filtered visibility. y is the part of that result contributed
// by depth smoothing over a fully covered central footprint.
fn atlas_visibility(light: LiveLight, position: vec3<f32>, geometric: vec3<f32>) -> vec2<f32> {
    if light.flags.x == 0u { return vec2<f32>(-1.0,0.0); }
    if (light.flags.z & 255u)==2u {return vec2<f32>(sun_visibility(light,position,geometric),0.0);}
    let edge = f32(light.flags.y);
    let atlas_edge = f32(live_lights.counts.z);
    let sample = local_shadow(light,position,geometric,live_lights.counts.z);
    if sample.linear_z < SHADOW_NEAR { return vec2<f32>(1.0,0.0); }
    if any(abs(sample.uv - 0.5) >= vec2<f32>(0.5)) { return vec2<f32>(-1.0,0.0); }
    let lo = vec2<f32>(0.5);
    let hi = vec2<f32>(edge - 0.5);
    let uv = clamp(sample.uv*edge,lo,hi);
    let center = shadow_quad(sample,uv,atlas_edge);
    let search = min(5.5, edge * 0.016);
    let extent = light.radiance_extent.w/sample.pitch;
    let footprint = min(search,0.6*extent/sample.linear_z);
    // Each pair of corners shares one receiver-plane offset. Issue the
    // independent depth reads together before reducing the blocker gaps.
    var separation = max(max(center.x,center.y),max(center.z,center.w));
    let covered = all(center>vec4<f32>(0.0));
    var blocked = covered;
    if footprint>=0.5 {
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
    // Resolve very small gaps continuously across the projected texel.
    // Limit the transition in world units to preserve thin occluders.
    let width = min(0.008,sample.pitch*sample.linear_z)*SHADOW_NEAR/(sample.linear_z*sample.linear_z);
    let midpoint = 1.0-quad_filter(smoothstep(vec4<f32>(0.0),vec4<f32>(width),center),uv);
    let contact = vec2<f32>(midpoint,select(0.0,midpoint,covered));
    if footprint<0.5 || blocked {return contact;}
    // Difference of inverse depths gives the penumbra in texels directly.
    let far = light.direction_far.w;
    let penumbra = extent*separation*(far-SHADOW_NEAR)/(far*SHADOW_NEAR);
    let radius = min(search,0.42*penumbra);
    if radius<0.35 {return contact;}
    let count = live_lights.counts.w;
    let limit = vec2<f32>(0.5,edge-0.5);
    var taps = midpoint+filter_cross(sample,uv,vec2<f32>(0.85,0.07)*radius,limit,atlas_edge);
    if count>=8u {
        taps += filter_cross(sample,uv,vec2<f32>(0.34,0.14)*radius,limit,atlas_edge);
    }
    if count>=12u {
        taps += filter_cross(sample,uv,vec2<f32>(0.55,0.65)*radius,limit,atlas_edge);
    }
    return mix(contact,vec2<f32>(taps,contact.y)/f32(count+1u),smoothstep(0.35,1.0,radius));
}

fn live_shadow(light: LiveLight, position: vec3<f32>, geometric: vec3<f32>, incident: vec3<f32>) -> f32 {
    if light.flags.w == 2u { return 1.0; }
    let kind = light.flags.z & 255u;
    if kind == 5u { return flashlight_visibility(position, geometric, incident); }
    let shadow = atlas_visibility(light, position, geometric);
    let skip = excluded_root();
    // An atlas depth can belong to the receiver itself. With body shadows
    // disabled, recheck occluded points against the rest of the scene.
    if skip == 0u {
        if shadow.x >= 0.0 && shadow.y == 0.0 {return shadow.x;}
    } else if shadow.x >= 0.999 {return shadow.x;}
    let origin = select(light.position_range.xyz, position + incident * 128.0, kind == 2u);
    let live = segment_visibility(position + geometric * 0.003, origin - incident * 0.016, probe_view.counts.xyz, skip);
    if shadow.x < 0.0 || skip != 0u {return live;}
    // If all four centre taps see a blocker, smoothing a small depth
    // difference can transmit light through a thin joint. Remove only
    // that contribution on a confirmed hit. Keep the wider soft shadow
    // and never brighten a filtered edge on a miss.
    return max(0.0,shadow.x-shadow.y*(1.0-live));
}

fn light_at(light: LiveLight, position: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, view: vec3<f32>, water: u32) -> Direct {
    var result: Direct;
    let sample = emitter_sample(light,position,live_lights.cabin);
    if sample.attenuation <= 0.0 { return result; }
    let incoming = sample.incoming;
    let attenuation = sample.attenuation;
    let solid_angle = sample.extent;
    let nl = saturate(dot(normal, incoming));
    if nl <= 0.0 || dot(geometric, incoming) <= 0.0 { return result; }
    let visibility = live_shadow(light, position, geometric, incoming);
    let weight = attenuation * nl * visibility;
    let irradiance = light.radiance_extent.rgb * weight;
    if water != 0u && light.focus.w > 0.0 && incoming.y > 0.0 {
        let node = caustics.nodes[water - 1u];
        let depth = node.min.w - position.y;
        let entry = position.xz + incoming.xz * (depth / max(0.000001, incoming.y));
        if ((light.flags.z & 255u) == 2u || light.position_range.y > node.min.w) && caustic_contains(node,entry) {
            result.focused = light.focus.rgb * weight;
        }
    }
    // Pigment excitation follows the actual lamp aperture, radial falloff
    // and blocker visibility. It never changes radiance or diffuse bounce.
    if (light.flags.z & 255u) < 2u && light.axis_u.w > 0.0 {
        let delta = light.position_range.xyz - position;
        let d = delta - aperture_offset(delta,light.axis_u.xyz) - aperture_offset(delta,light.axis_v.xyz);
        let t = length(d) / max(light.position_range.w, 0.000001);
        if t < 1.0 {
            let curve = (light.flags.z >> 8u) & 255u;
            var falloff = 1.0 - smoothstep(0.0, 1.0, t);
            if curve == 1u { falloff = 1.0 - t; }
            if curve == 2u { falloff = 1.0; }
            result.ultraviolet = light.axis_u.w * visibility * nl * falloff;
        }
    }
    result.diffuse = irradiance;
    result.visibility = vec2<f32>(visibility,1.0)*(attenuation*nl);
    let optics = direct_optics();
    if any(optics.xyz > vec3<f32>(0.0)) {
        // Isotropic GGX, height-correlated Smith visibility, Schlick Fresnel.
        // Radiometric units here include the Lambert 1/pi.
        let half_dir = (incoming + view) * inverseSqrt(max(1e-8, dot(incoming + view, incoming + view)));
        let nv = max(0.001, dot(normal, view));
        let nh = saturate(dot(normal, half_dir));
        let vh = saturate(dot(view, half_dir));
        let alpha = clamp(optics.w * optics.w + 0.45 * solid_angle, 0.035, 1.0);
        let a2 = alpha * alpha;
        let q = (nh * a2 - nh) * nh + 1.0;
        let distribution = a2 / (q * q);
        let masking = 0.5 / (nl * sqrt(nv * nv * (1.0 - a2) + a2) + nv * sqrt(nl * nl * (1.0 - a2) + a2));
        let f0 = clamp(optics.xyz, vec3<f32>(0.0), vec3<f32>(1.0));
        let f90 = min(f0 * 50.0, max(f0, vec3<f32>(1.0 - optics.w)));
        let fresnel = mix(f0, f90, pow(1.0 - vh, 5.0));
        result.diffuse *= 1.0 - fresnel;
        result.specular = irradiance * fresnel * (distribution * masking);
    }
    return result;
}

fn cluster_offset(position: vec3<f32>, grid: vec4<u32>) -> u32 {
    let clip = camera.view_projection * vec4<f32>(position, 1.0);
    let coord = saturate(clip.xy / max(1e-7, clip.w) * 0.5 + 0.5);
    let tile = min(vec2<u32>(coord * vec2<f32>(grid.xy)), grid.xy - 1u);
    let slice = cluster_slice(clip.w, grid.z);
    return ((slice * grid.y + tile.y) * grid.x + tile.x) * grid.w;
}

fn direct_lighting(position: vec3<f32>, geometric: vec3<f32>, normal: vec3<f32>, view: vec3<f32>) -> Direct {
    var result: Direct;
    let water = caustic_volume(position, geometric);
    result.water = water;
    let grid = live_lights.grid;
    // A world with only global sources needs no local bitset.
    if live_lights.counts.y == 0u { return result; }
    let offset = cluster_offset(position, grid);
    // Treat the short global tail as dense words after the per-cell bitset.
    // A single call site keeps shadow filtering and material work shared.
    let globals = live_lights.counts.y - live_lights.counts.x;
    for (var word = 0u; word < grid.w + (globals + 31u) / 32u; word++) {
        var mask: u32;
        var base: u32;
        if word < grid.w {
            base = 32u * word;
            mask = cluster_bits[offset + word];
        } else {
            base = live_lights.counts.x + (word-grid.w)*32u;
            mask = 0xffffffffu >> (32u - min(32u, live_lights.counts.y - base));
        }
        while mask != 0u {
            let index = base + firstTrailingBit(mask);
            mask &= mask - 1u;
            let contribution = light_at(live_lights.items[index], position, geometric, normal, view, water);
            result.diffuse += contribution.diffuse;
            result.specular += contribution.specular;
            result.visibility += contribution.visibility;
            result.focused += contribution.focused;
            result.ultraviolet += contribution.ultraviolet;
        }
    }
    return result;
}
