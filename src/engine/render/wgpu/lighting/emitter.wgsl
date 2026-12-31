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

struct ShadowReceiver {
    uv: vec2<f32>,
    linear_z: f32,
    layer: i32,
    gradient: vec2<f32>,
    reference: f32,
    pitch: f32,
    tile: vec2<f32>,
    face: u32,
};

// Project the receiver plane as well as its position. Perspective depth
// is affine on this plane, so a filter tap can compare against the depth
// at its own texel without displacing the contact along the normal.
fn local_shadow(light: LiveLight, point: vec3<f32>, normal: vec3<f32>, atlas_edge: u32) -> ShadowReceiver {
    let base = i32(light.flags.x) - 1;
    let offset = point - light.position_range.xyz;
    let size = abs(offset);
    let sign_axis = select(vec3<f32>(-1.0), vec3<f32>(1.0), offset >= vec3<f32>(0.0));
    var axis: vec2<f32>;
    var plane: vec2<f32>;
    var face = 0;
    var z = max(max(size.x,size.y),size.z);
    var half = SHADOW_GUARD;
    if (light.flags.z & 255u)==6u {
        let u = light.axis_u.xyz;
        let v = light.axis_v.xyz;
        half = inverseSqrt(dot(u,u));
        plane = vec2<f32>(dot(offset,u),-dot(offset,v))*half;
        axis = vec2<f32>(dot(normal,u),-dot(normal,v))*half;
        z = dot(offset,light.direction_far.xyz);
    } else if size.x >= max(size.y, size.z) {
        plane = vec2<f32>(offset.z * sign_axis.x, -offset.y);
        axis = vec2<f32>(normal.z * sign_axis.x, -normal.y);
        face = select(1, 0, offset.x >= 0.0);
    } else if size.y >= size.z {
        plane = vec2<f32>(offset.x * sign_axis.y, -offset.z);
        axis = vec2<f32>(normal.x * sign_axis.y, -normal.z);
        face = select(3, 2, offset.y >= 0.0);
    } else {
        plane = vec2<f32>(-offset.x * sign_axis.z, -offset.y);
        axis = vec2<f32>(-normal.x * sign_axis.z, -normal.y);
        face = select(5, 4, offset.z >= 0.0);
    }
    // A missing face follows the nonresident ray path in both readers.
    // At the smallest packed edge (128), GUARD leaves >2 centre texels
    // on each side. Wider taps are clamped to this tile’s texel centres.
    if ((light.flags.z >> 16u) & (1u << u32(face))) != 0u {
        return ShadowReceiver(vec2<f32>(-1.0),SHADOW_NEAR,-1,vec2<f32>(0.0),0.0,0.0,vec2<f32>(0.0),0u);
    }
    let far = light.direction_far.w;
    let scale = far/(far-SHADOW_NEAR);
    let depth = max(z,SHADOW_NEAR);
    let pitch = 2.0*half/f32(light.flags.y);
    let rate = SHADOW_NEAR*scale/max(0.01*depth,-dot(normal,offset));
    let reference = (1.0-SHADOW_NEAR/depth)*scale - 0.0008*rate/depth;
    let compact = light.flags.y < atlas_edge;
    let layer = base+select(face,face>>2u,compact);
    let tile = select(vec2<i32>(0),vec2<i32>(face&1,(face>>1u)&1),compact);
    return ShadowReceiver(0.5+0.5*plane/(depth*half),z,layer,axis*(pitch*rate),reference,pitch,
        vec2<f32>(tile)*f32(light.flags.y),u32(face));
}

fn sun_gradient(light: LiveLight, n: vec3<f32>, texel: f32) -> vec2<f32> {
    let axis = vec2<f32>(dot(n,light.axis_u.xyz),-dot(n,light.axis_v.xyz));
    return texel*axis/max(0.015,dot(n,light.direction_far.xyz));
}

// A gather makes the four centre comparisons at individual texel depths.
// Component order is lower left, lower right, upper right, upper left.
fn shadow_quad(sample: ShadowReceiver, uv: vec2<f32>, atlas_edge: f32) -> vec4<f32> {
    // Centre the gather between the four texels. Rounding at a hardware
    // sub-texel boundary must not shift the taps relative to the weights.
    let center = floor(uv-0.5)+1.0;
    let depth = textureGather(shadow_maps,probe_sampler,(sample.tile+center)/atlas_edge,sample.layer);
    let g = sample.gradient;
    let base = sample.reference-dot(g,fract(uv-0.5));
    return min(vec4<f32>(1.0),base+vec4<f32>(g.y,g.x+g.y,g.x,0.0))-depth;
}

fn quad_filter(values: vec4<f32>, uv: vec2<f32>) -> f32 {
    let f = fract(uv-0.5);
    let column = mix(values.wx,values.zy,vec2<f32>(f.x));
    return mix(column.x,column.y,f.y);
}

fn shadow_visibility(gap: vec4<f32>, uv: vec2<f32>) -> f32 {
    return quad_filter(select(vec4<f32>(0.0),vec4<f32>(1.0),gap<=vec4<f32>(0.0)),uv);
}

struct LightSample {
    incoming: vec3<f32>,
    attenuation: f32,
    extent: f32,
};

fn aperture_offset(offset: vec3<f32>, axis: vec3<f32>) -> vec3<f32> {
    return axis * clamp(dot(offset, axis) / max(1e-9, dot(axis, axis)), -1.0, 1.0);
}

// The all-local shader can test the receiver hemisphere before evaluating
// the aperture, without carrying the spot, sun and cabin paths in its loop.
fn aperture_sample(light: LiveLight, delta: vec3<f32>) -> LightSample {
    let ceiling = (light.flags.z & 255u) == 1u;
    if ceiling && (delta.y <= 0.0 || delta.y > light.axis_v.w) {return LightSample();}
    let d = delta - aperture_offset(delta,light.axis_u.xyz) - aperture_offset(delta,light.axis_v.xyz);
    let reach = select(dot(d,d),dot(d.xz,d.xz),ceiling);
    let range = light.position_range.w;
    if reach >= range * range {return LightSample();}
    let t = sqrt(reach) / range;
    let falloff = (light.flags.z >> 8u) & 255u;
    var attenuation = 1.0;
    if falloff == 0u {attenuation = (1.0-t)*(1.0-t)*(1.0+2.0*t);}
    if falloff == 1u {attenuation = 1.0-t;}
    let inverse = inverseSqrt(max(dot(delta,delta),1e-9));
    let incoming = delta * inverse;
    if ceiling {attenuation *= max(incoming.y,0.0);}
    return LightSample(incoming,attenuation,light.radiance_extent.w*inverse);
}

// Direct and diffuse bounce evaluate identical shape, colour, range and falloff.
fn emitter_sample(light: LiveLight, position: vec3<f32>, cabin: Cabin) -> LightSample {
    var result: LightSample;
    let kind = light.flags.z & 255u;
    var incoming = light.direction_far.xyz;
    var attenuation = 1.0;
    let solid_angle = light.radiance_extent.w;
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
        return aperture_sample(light,delta);
    }
    return LightSample(incoming, attenuation, solid_angle);
}
