const BLEND_RECEIVER = 1u<<27u;

// CPU alignment: twenty-seven 16-byte rows followed by a bounded list of updates.
struct ProbeView {
    size_frame: vec4<u32>,
    outer_size: vec4<u32>,
    support: array<array<vec4<f32>,2>,2>,
    sites: array<vec4<f32>,2>,
    near_min: vec3<i32>,
    fixed_locals: u32,
    far_min: vec3<i32>,
    clustered: u32,
    geometry_version: u32,
    lamp_version: u32,
    binary_mobile: u32,
    switch_pages: u32,
    shadow_version: u32,
    shadow_padding: u32,
    moving_lights: vec2<u32>,
    pose_sweep: array<vec4<f32>,2>,
    dirty_faces: array<vec4<u32>,4>,
    spacing: vec4<f32>,
    sky: vec3<f32>,
    fine_filter: u32,
    region: vec4<f32>,
    counts: vec4<u32>,
    controls: vec4<u32>,
    reflections: array<vec4<f32>, 2>,
    // Previous origins. Near w permits diffuse validation. Far w selects
    // moving (0), replace endpoints (1) or validate exact keys (2).
    // A wrapped frame stamp disables these caches (-1).
    previous: array<vec4<i32>, 2>,
};

struct Updates {
    view: ProbeView,
    jobs: array<vec4<i32>,512>,
};

// Bits follow probe_corner's x/y/z ordering. A band has exactly two
// choices on each axis, including when it extends one cell on both sides.
fn active_corners(probe_view: ProbeView, base: vec3<i32>, step: vec3<f32>, group: u32) -> u32 {
    let extended = vec3<u32>(group)==vec3<u32>(2u,3u,4u);
    let shift = select(vec3<i32>(0),vec3<i32>(1),extended);
    let a = (vec3<f32>(base-shift)+PROBE_CENTER)*step;
    let b = (vec3<f32>(base+1+shift)+PROBE_CENTER)*step;
    let low = probe_view.sites[0].xyz;
    let high = probe_view.sites[1].xyz;
    let first = select(vec3<u32>(0u),vec3<u32>(0x55u,0x33u,0x0fu),(a>=low)&(a<=high));
    let last = select(vec3<u32>(0u),vec3<u32>(0xaau,0xccu,0xf0u),(b>=low)&(b<=high));
    let axes = first | last;
    return axes.x & axes.y & axes.z;
}

// A noncardinal receiver must use its original full-precision normal.
fn exact_axis(n: vec3<f32>) -> u32 {
    if abs(n.x)==1.0 && all(n.yz==vec2<f32>(0.0)) {return select(1u,2u,n.x>0.0);}
    if abs(n.y)==1.0 && all(n.xz==vec2<f32>(0.0)) {return select(3u,4u,n.y>0.0);}
    if abs(n.z)==1.0 && all(n.xy==vec2<f32>(0.0)) {return select(5u,6u,n.z>0.0);}
    return 0u;
}

fn updated_faces(view: ProbeView, index: u32) -> u32 {
    let word = view.dirty_faces[(index>>4u)&3u][(index>>2u)&3u];
    return (word>>((index&3u)*8u))&63u;
}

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
fn probe_size(view: ProbeView, outer: bool) -> vec3<i32> {
    return vec3<i32>(select(view.size_frame.xyz,view.outer_size.xyz,outer));
}
// Match Profile::texture_size. Pack both independent tori into one
// 128-tile-wide texture without assuming either has a square footprint.
fn probe_tile_at(size: vec3<i32>, slot: vec3<i32>, start: i32) -> vec2<i32> {
    let flat = start + slot.x + size.x * (slot.y + size.y * slot.z);
    return vec2<i32>((flat & 127)*18, (flat >> 7u)*20);
}
// Match Site::needs_full_update. Radiance-only motion also needs all
// eight phases, but leaves the refined visibility planes in place.
fn complete_probe(flags: i32) -> bool {
    return (flags & 4)!=0 || ((flags & 2)!=0 && (u32(flags)>>3u)==0u);
}
// Refinement phases 1..4 each replace a quarter of the initial plane
// map. A full update skips to phase eight and must finish all four now.
fn publish_all_planes(missing: bool, complete: bool, samples: f32) -> bool {
    return missing || (complete && samples<5.0);
}
// A switch can only remove the part of the later bounce that depended
// on lost incident light. Compare the same angular samples, allowing a
// binary16 spacing for the previous coefficients. The DC term measures
// energy, while the higher bands preserve the direction of both terms.
fn switched_bands(prior: f32, primary: vec4<f32>, current: vec4<f32>) -> vec4<f32> {
    let loss = prior-current.x;
    if loss <= max(prior/1024.0,1.0/16777216.0) {return current;}
    let retained = primary.x/(primary.x+loss);
    return mix(primary,current,retained);
}

fn probe_stratum(phase: i32, channel: i32) -> vec2<i32> {
    // First eight texels store the lobe, two status records and padding.
    let row = channel + 1;
    return vec2<i32>((row&1)*8 + phase,row>>1);
}
// Each workgroup owns a 16×16 block for first-hit planes followed by
// four rows of status and lobe data. Match SCRATCH on the host.
fn probe_work(index: u32) -> vec2<i32> {
    return vec2<i32>(i32(index%32u)*16,i32(index/32u)*20);
}
// Decode the octahedral direction at the texel centre in sixteenths.
fn plane_sector(pixel: vec2<i32>) -> u32 {
    let p = pixel*2-vec2<i32>(15);
    let z = 16-abs(p.x)-abs(p.y);
    let xy = select(abs(p),vec2<i32>(16)-abs(p.yx),z<0);
    let axis = select(select(0u,8u,xy.y>xy.x),16u,abs(z)>max(xy.x,xy.y));
    let octant = select(0u,1u,p.x>0) | select(0u,2u,p.y>0) | select(0u,4u,z>0);
    return 1u<<(axis+octant);
}

fn probe_subcell(phase: u32) -> vec2<i32> {
    let index = phase-1u;
    return vec2<i32>(i32(index&1u),i32(index>>1u));
}
fn probe_tile(view: ProbeView, cell: vec3<i32>, outer: bool) -> vec2<i32> {
    let size = probe_size(view,outer);
    let rem = cell % size;
    let slot = select(rem, rem + size, rem < vec3<i32>(0));
    return probe_tile_at(size,slot,select(0,i32(view.outer_size.w),outer));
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
// The receiver prepass reserves zero for the exact geometric normal.
fn material_axis(code: u32) -> vec3<f32> {
    let d = vec2<f32>(f32(code&65535u),f32(code>>16u))*(2.0/65535.0)-1.0;
    let z = 1.0-abs(d.x)-abs(d.y);
    let xy = select(d,(1.0-abs(d.yx))*oct_sign(d),z<0.0);
    return normalize(vec3<f32>(xy,z));
}
fn receiver_to_probe(offset: vec3<f32>) -> vec3<f32> {
    // Shorten the actual segment. Offsetting along the normal can put
    // its endpoint behind the adjoining face of a concave corner.
    let margin = 0.0002;
    let fraction = margin/max(length(offset),2.0*margin);
    return offset*(1.0-fraction);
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
// Four independent half-spaces. A plane can extend beyond a finite
// blocker at a silhouette, and a floor sample cannot vote away a wall.
// Resolve uncertain footprints against the current triangles.
const PROBE_UNCERTAIN = -1.0;
fn plane_visibility(nx: vec4<f32>, ny: vec4<f32>, nz: vec4<f32>, offset: vec3<f32>) -> f32 {
    let n2 = nx*nx+ny*ny+nz*nz;
    let excess = nx*offset.x+ny*offset.y+nz*offset.z-vec4<f32>(1.0);
    let signed_distance = excess*inverseSqrt(max(n2,vec4<f32>(0.00001)));
    if all(signed_distance <= vec4<f32>(0.002)) { return 1.0; }
    // One octahedral footprint can straddle the lip of a recess even
    // when its four centres land on the same side of the edge.
    if all(signed_distance > vec4<f32>(0.20*length(offset))) { return 0.0; }
    return PROBE_UNCERTAIN;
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
