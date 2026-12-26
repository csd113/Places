struct ShadowPoint {
    uv: vec2<f32>,
    linear_z: f32,
    layer: i32,
};

const SHADOW_NEAR: f32 = 0.015;
const SHADOW_GUARD: f32 = 1.04;

// The near cascade has two texel grids per axis. Four texels of
// overlap on each interior edge keep all comparison taps on the tile.
fn sun_extent(light: LiveLight, level: u32) -> f32 {
    if level == 0u { return light.position_range.w/12.0; }
    return select(light.position_range.w,light.position_range.w/3.0,level==1u);
}
fn sun_coverage(light: LiveLight, level: u32) -> f32 {
    return sun_extent(light,level)*select(1.0,2.0,level==0u);
}

fn sun_plane(light: LiveLight, position: vec3<f32>) -> vec2<f32> {
    let offset = position-light.position_range.xyz;
    return vec2<f32>(dot(offset,light.axis_u.xyz),-dot(offset,light.axis_v.xyz));
}

fn sun_level(light: LiveLight, position: vec3<f32>) -> u32 {
    let plane = abs(sun_plane(light,position));
    let reach = max(plane.x,plane.y);
    return select(0u,1u,reach>=sun_coverage(light,0u)*0.96)
         + select(0u,1u,reach>=sun_coverage(light,1u)*0.96);
}

fn sunlight_projection(light: LiveLight, position: vec3<f32>, level: u32) -> ShadowPoint {
    var plane = sun_plane(light,position);
    let offset = position-light.position_range.xyz;
    let z = light.direction_far.w*0.5-dot(offset,light.direction_far.xyz);
    let half = sun_extent(light,level);
    var layer = level+3u;
    if level==0u {
        let sides = plane>=vec2<f32>(0.0);
        layer = select(0u,1u,sides.x) + select(0u,2u,sides.y);
        let shift = half-8.0*half/f32(light.flags.y);
        plane -= select(vec2<f32>(-shift),vec2<f32>(shift),sides);
    }
    return ShadowPoint(0.5+0.5*plane/half,z,i32(light.flags.x+layer)-1);
}

fn shadow_point(light: LiveLight, point: vec3<f32>) -> ShadowPoint {
    let base = i32(light.flags.x) - 1;
    let offset = point - light.position_range.xyz;
    if (light.flags.z & 255u) == 2u {
        return sunlight_projection(light,point,sun_level(light,point));
    }
    if (light.flags.z & 255u) == 6u {
        let plane = vec2<f32>(dot(offset,light.axis_u.xyz),-dot(offset,light.axis_v.xyz));
        let z = dot(offset,light.direction_far.xyz);
        return ShadowPoint(0.5+0.5*plane/max(z,SHADOW_NEAR),z,base);
    }
    let size = abs(offset);
    let sign_axis = select(vec3<f32>(-1.0), vec3<f32>(1.0), offset >= vec3<f32>(0.0));
    var uv: vec2<f32>;
    var face: i32;
    if size.x >= max(size.y, size.z) {
        uv = vec2<f32>(offset.z * sign_axis.x, -offset.y);
        face = select(1, 0, offset.x >= 0.0);
    } else if size.y >= size.z {
        uv = vec2<f32>(offset.x * sign_axis.y, -offset.z);
        face = select(3, 2, offset.y >= 0.0);
    } else {
        uv = vec2<f32>(-offset.x * sign_axis.z, -offset.y);
        face = select(5, 4, offset.z >= 0.0);
    }
    let z = max(max(size.x, size.y), size.z);
    return ShadowPoint(0.5 + 0.5 * uv / (max(z, SHADOW_NEAR) * SHADOW_GUARD), z, base + face);
}

struct LightSample {
    incoming: vec3<f32>,
    attenuation: f32,
    extent: f32,
};

fn aperture_offset(offset: vec3<f32>, axis: vec3<f32>) -> vec3<f32> {
    return axis * clamp(dot(offset, axis) / max(1e-9, dot(axis, axis)), -1.0, 1.0);
}

// Direct and diffuse bounce evaluate identical shape, colour, range and falloff.
fn emitter_sample(light: LiveLight, position: vec3<f32>, cabin: Cabin) -> LightSample {
    var result: LightSample;
    let kind = light.flags.z & 255u;
    var incoming = light.direction_far.xyz;
    var attenuation = 1.0;
    var solid_angle = light.radiance_extent.w;
    if kind != 2u {
        let delta = light.position_range.xyz - position;
        if kind>=3u {
            let r = light.position_range.w;
            let d2 = dot(delta,delta);
            if d2>=r*r || d2<=1e-12 {return result;}
            let d = sqrt(d2);
            incoming = delta/d;
            if kind>=5u {
                let cone = smoothstep(light.axis_u.w,light.axis_v.w,dot(light.direction_far.xyz,-incoming));
                let radial = d2/(r*r);
                let window = 1.0-radial*radial;
                attenuation = cone*window*window/(1.0+d2);
            } else {
                if kind==4u && !cabin_light_visible(light,cabin,position) {return result;}
                let window = 1.0-d/r;
                attenuation = window*window;
            }
            return LightSample(incoming,attenuation,solid_angle/d);
        }
        let d = delta - aperture_offset(delta, light.axis_u.xyz) - aperture_offset(delta, light.axis_v.xyz);
        let distance_sq = dot(d, d);
        let ceiling = kind == 1u;
        let reach = select(distance_sq, dot(d.xz, d.xz), ceiling);
        let range = light.position_range.w;
        if reach >= range * range || (ceiling && (delta.y <= 0.0 || delta.y > light.axis_v.w)) { return result; }
        let t = sqrt(reach) / range;
        let falloff = (light.flags.z >> 8u) & 255u;
        if falloff == 0u { attenuation = (1.0 - t) * (1.0 - t) * (1.0 + 2.0 * t); }
        if falloff == 1u { attenuation = 1.0 - t; }
        let inverse = inverseSqrt(max(dot(delta, delta), 1e-9));
        incoming = delta * inverse;
        if ceiling { attenuation *= max(incoming.y, 0.0); }
        solid_angle *= inverse;
    }
    return LightSample(incoming, attenuation, solid_angle);
}
