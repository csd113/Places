// CPU alignment: twelve 16-byte rows followed by a bounded list of updates.
struct ProbeView {
    size_frame: vec4<u32>,
    near_min: vec4<i32>,
    far_min: vec4<i32>,
    spacing: vec4<f32>,
    sky: vec4<f32>,
    region: vec4<f32>,
    counts: vec4<u32>,
    controls: vec4<u32>,
    reflections: array<vec4<f32>, 2>,
    previous: array<vec4<i32>, 2>,
};

const PROBE_CENTER: vec3<f32> = vec3<f32>(0.43,0.51,0.57);

fn probe_step(view: ProbeView, outer: bool) -> vec3<f32> {
    return select(view.spacing.xyx,view.spacing.zwz,outer);
}
fn probe_minimum(view: ProbeView, outer: bool) -> vec3<i32> {
    return select(view.near_min.xyz,view.far_min.xyz,outer);
}
fn probe_tag(cell: vec3<i32>) -> vec3<f32> {
    return vec3<f32>(cell & vec3<i32>(2047));
}
fn probe_stamp(view: ProbeView) -> f32 {
    return f32((view.size_frame.w & 1023u) + 1u);
}
const PLANE_START = vec2<i32>(1,3);
fn probe_tile_at(size: vec3<i32>, slot: vec3<i32>, outer: bool) -> vec2<i32> {
    return vec2<i32>((slot.x+size.x*slot.y)*18,(slot.z+select(0,size.z,outer))*20);
}
fn probe_stratum(phase: i32, channel: i32) -> vec2<i32> {
    // First eight texels are reserved for the filtered lobe and status.
    let row = channel + 1;
    return vec2<i32>((row&1)*8 + phase,row>>1);
}
fn probe_subcell(phase: u32) -> vec2<i32> {
    let index = phase-1u;
    return vec2<i32>(i32(index&1u),i32(index>>1u));
}
fn probe_tile(view: ProbeView, cell: vec3<i32>, outer: bool) -> vec2<i32> {
    let size = vec3<i32>(view.size_frame.xyz);
    let rem = cell % size;
    let slot = select(rem, rem + size, rem < vec3<i32>(0));
    return probe_tile_at(size,slot,outer);
}
fn probe_position(view: ProbeView, cell: vec3<i32>, outer: bool) -> vec3<f32> {
    return (vec3<f32>(cell)+PROBE_CENTER)*probe_step(view,outer);
}
fn oct_sign(value: vec2<f32>) -> vec2<f32> {
    return select(vec2<f32>(-1.0),vec2<f32>(1.0),value>=vec2<f32>(0.0));
}
fn probe_oct(direction: vec3<f32>) -> vec2<f32> {
    let unit = direction.xy/max(dot(abs(direction),vec3<f32>(1.0)),1.0e-8);
    let folded = (1.0 - abs(unit.yx))*oct_sign(unit);
    return select(unit,folded,direction.z<0.0)*0.5+0.5;
}
fn receiver_to_probe(offset: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    // Test sidedness at the real surface. Bias the visibility query at
    // most halfway toward the probe, never through a nearby owner.
    let clearance = dot(offset,normal);
    return offset-normal*clamp(0.5*clearance,0.0,0.046);
}

// Represent the first intersection plane in probe-relative coordinates.
// For any visible receiver x on this side of the hit, dot(plane,x) <= 1.
// The inequality remains true when the texel footprint covers different
// faces of a convex corner. Filtering radial depths alone shrinks corners.
fn probe_plane(depth: f32, direction: vec3<f32>, facing: vec3<f32>) -> vec3<f32> {
    let a = dot(-facing,direction);
    if a<0.015 {return direction/max(0.001,depth);}
    return -facing/max(depth*a,0.0001);
}
fn probe_clearance(hit: vec4<f32>, offset: vec3<f32>) -> f32 {
    let excess = max(0.0,dot(hit.yzw,offset)-1.0);
    let mean_square = max(dot(hit.yzw,hit.yzw),0.00001);
    let metric = excess*inverseSqrt(mean_square);
    // A mixed footprint at a silhouette has less certainty than multiple
    // hits on one plane. The second moment bounds this transition. Keep
    // the tight, terminal cutoff on continuous walls at every spacing.
    let variance = saturate((hit.x-mean_square)/mean_square);
    let width = 0.078 + 0.42*smoothstep(0.003,0.48,variance);
    let clear = 1.0-smoothstep(0.006,width,metric);
    return clear*clear;
}
// Keep corner planes separate until after the half-space tests. Averaging
// their normals first lets the floor hide the fact that a ray crossed a wall.
fn plane_visibility(nx: vec4<f32>, ny: vec4<f32>, nz: vec4<f32>, offset: vec3<f32>, f: vec2<f32>) -> f32 {
    let n2 = nx*nx+ny*ny+nz*nz;
    let excess = nx*offset.x+ny*offset.y+nz*offset.z-vec4<f32>(1.0);
    let signed_distance = excess*inverseSqrt(max(n2,vec4<f32>(0.00001)));
    let blocked = smoothstep(vec4<f32>(0.002),vec4<f32>(0.028),signed_distance);
    // Gather order is lower left, lower right, upper right, upper left.
    let column = mix(blocked.wx,blocked.zy,vec2<f32>(f.x));
    let coverage = mix(column.x,column.y,f.y);
    // The footprint must have a visible majority. Fade its support
    // continuously to zero as the split approaches an even vote.
    let support = saturate(1.0-2.0*coverage);
    return support*support;
}
// A nearby bounce cutoff is not a sky boundary. With an active sky the
// same BVH walk must exclude distant occluders before accepting a miss.
// This finite upper bound exceeds the world extent and passes ray_valid.
fn probe_reach(local_limit: f32, sky: vec3<f32>) -> f32 {
    return select(local_limit,1.0e10,any(sky>vec3<f32>(0.0)));
}
fn later_bounce(energy: vec3<f32>) -> vec3<f32> {
    // Diffuse reflectance accounts for absorption at the next hit.
    // Bound the loop gain even on near-white surfaces (0.90 * 0.86)
    // and limit the impact of an isolated bright sample.
    return min(vec3<f32>(2.0),energy)*0.90;
}
fn probe_lobe(r: vec4<f32>,g: vec4<f32>,b: vec4<f32>,normal: vec3<f32>) -> vec3<f32> {
    let basis = vec4<f32>(1.0,normal);
    return max(vec3<f32>(dot(r,basis),dot(g,basis),dot(b,basis)), vec3<f32>(0.0));
}
