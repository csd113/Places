// A visibility query runs from one exact probe site to a point on a
// receiver. Cache only a conservative list of candidate triangles for all
// endpoints in a small box. We never reuse the irradiance of another pixel.
//
// Each 128-byte slot has separate requests and committed keys. Only the
// refresh dispatch can write a key or its list. A lookup that cannot use
// the committed list requests a slot and uses the full tree this frame.
const MAX_FACES = 20u;
const COMPLETE = 0xffffffffu;
// Keep the persistent (world and rigid) prefix length in the low byte.
// The second byte counts live posed triangles appended for this frame.
// Only a truncated list still needs a posed tree walk on a miss.
const PREFIX_MASK = 255u;
const POSE_BLOCKER = 0x40000000u;
const CHECK_POSES = 0x80000000u;
const PATH_BLOCKED = 0u;
const PATH_CLEAR = 1u;
const PATH_UNKNOWN = 2u;
struct PathTile {
    key: vec4<i32>,
    request: vec4<i32>,
    count: u32,
    last: atomic<u32>,
    busy: atomic<u32>,
    // Prefix of faces in the immutable world, before any rigid instances.
    fixed_count: u32,
    faces: array<u32,20>,
};

// A fine cell has eight probe sites and eight receiver octants. Each
// byte covers the paths from one octant to the eight sites, with x as
// the low bit in both indices. The low and high words split on z.
fn octant_taps(paths: vec2<u32>, point: vec3<f32>, center: vec3<f32>) -> u32 {
    let positive = point>=center;
    let shift = select(0u,8u,positive.x) | select(0u,16u,positive.y);
    return (select(paths.x,paths.y,positive.z)>>shift) & 255u;
}

// A segment stays between its endpoints on each axis. If a box lies
// wholly on one side, only receivers on that side or corners reaching
// it can contribute. A box crossing the centre excludes nothing.
fn axis_paths(lo: f32, hi: f32, extent: f32, receivers: vec2<u32>, taps: u32) -> vec2<u32> {
    let gap = max(lo,-hi);
    if gap<=0.0 {return vec2<u32>(0xffffffffu);}
    let points = select(~receivers,receivers,lo>0.0);
    let sites = select(~taps,taps,lo>0.0);
    return points | vec2<u32>(select(0u,sites,gap<=extent));
}

fn possible_paths(low: vec3<f32>, high: vec3<f32>, center: vec3<f32>,
                  step: vec3<f32>, margin: vec3<f32>) -> vec2<u32> {
    let lo = low-center-margin;
    let hi = high-center+margin;
    // Half a cell plus the 0.56-cell footprint bias bounds every
    // receiver. The actual probe endpoint lies only half a cell away.
    if any(max(lo,-hi)>step*1.06) {return vec2<u32>(0u);}
    return axis_paths(lo.x,hi.x,step.x*0.5,vec2<u32>(0xff00ff00u),0xaaaaaaaau)
         & axis_paths(lo.y,hi.y,step.y*0.5,vec2<u32>(0xffff0000u),0xccccccccu)
         & axis_paths(lo.z,hi.z,step.z*0.5,vec2<u32>(0u,0xffffffffu),0xf0f0f0f0u);
}

// Keep the box narrow across an axis-aligned wall. Dense regions may
// subdivide by four at each level, without changing the actual ray.
fn patch_scale(axis: u32, level: u32) -> vec3<f32> {
    // The coarsest 3D box has no thin axis to limit candidate faces.
    // Halve its extent so a small rotation does not immediately exhaust
    // every list on a moving surface.
    let base = select(8.0,16.0,axis==3u && level==0u);
    let scale = vec3<f32>(base*f32(1u<<(level*2u)));
    return select(scale,vec3<f32>(32768.0),vec3<u32>(axis)==vec3<u32>(0u,1u,2u));
}

// The centre and cell offset are integers. The low nibble holds the
// occupancy bit, narrow axis and grid. Three six-bit offsets follow,
// then the subdivision level. Never truncate an out-of-range address.
fn patch_key(point: vec3<f32>, cell: vec3<i32>, step: vec3<f32>,
             axis: u32, level: u32, outer: bool) -> vec4<i32> {
    let scale = patch_scale(axis,level);
    let pos = vec3<i32>(round(point*scale));
    let base = vec3<i32>(floor((vec3<f32>(pos)/scale)/step-PROBE_CENTER));
    let offset = cell-base+32;
    if any(offset<vec3<i32>(0)) || any(offset>=vec3<i32>(64)) { return vec4<i32>(0); }
    let span = vec3<u32>(offset);
    let bits = (span.x<<4u) | (span.y<<10u) | (span.z<<16u) | (axis<<1u) | (level<<22u);
    return vec4<i32>(pos,i32(bits | select(1u,9u,outer)));
}

fn patch_hash(key: vec4<i32>) -> u32 {
    let q = vec4<u32>(key);
    var h = (q.x*0x8da6b343u) ^ (q.y*0xd8163841u) ^ (q.z*0xcb1ab31fu) ^ (q.w*0x9e3779b9u);
    h = (h^(h>>16u))*0x7feb352du;
    h = (h^(h>>15u))*0x846ca68bu;
    return (h^(h>>16u)) | 1u;
}

// Test the same scalar triple products as ray_triangle before division.
// Each numerator is linear in the ray vector. Projecting the half-widths
// onto its coefficients bounds that numerator for every point in the box.
// Return 0 for no hit, 1 for an exact test, 2 for complete coverage.
fn classify(origin: vec3<f32>, ray: vec3<f32>, radius: vec3<f32>,
            a: vec3<f32>, e0: vec3<f32>, e1: vec3<f32>, fixed: bool) -> u32 {
    let offset = origin-a;
    let cross_r = cross(offset,e0);
    let t = dot(e1,cross_r);
    let s = select(-1.0,1.0,t>=0.0);
    let det = s*cross(e1,e0);
    let b = s*cross(e1,offset);
    let c = s*cross_r;
    let x = det-b-c;
    let d = dot(det,ray);
    let w = dot(abs(det),radius);
    let longest = length(ray)+length(radius);
    // A transformed ray has the same parameter but a different length.
    // Apply a world-distance endpoint margin only in the fixed mesh.
    let r = select(0.0,min(0.5,0.00019/max(0.0004,longest)),fixed);
    let scale = length(e0)*length(e1);
    let tolerance = (longest+length(offset))*0.0000038*scale;
    let dist = abs(t);
    if dist<tolerance { return 1u; }
    if (d+w)*(1.0-r)+tolerance<dist { return 0u; }
    let q = vec3<f32>(dot(b,ray),dot(c,ray),dot(x,ray));
    let h = radius*mat3x3<f32>(abs(b),abs(c),abs(x))+tolerance+0.000003*(abs(d)+w);
    if any(q+h<vec3<f32>(0.0)) { return 0u; }
    let shortest = length(ray)-length(radius);
    if fixed && shortest>0.0005 && (d-w)*(1.0-0.0003/shortest)-tolerance>dist
            && dist-tolerance>(d+w)*(0.00012/shortest) && all(q>h) { return 2u; }
    return 1u;
}

// A watertight barycentric allowance can extend just beyond the leaf
// bounds. Let the ordinary tree decide near-edge and endpoint hits.
fn ambiguous_hit(ray: Ray, tvw: vec3<f32>) -> bool {
    let edge = min(min(tvw.y,tvw.z),1.0-(tvw.y+tvw.z));
    let margin = 0.000002*max(1.0,ray.end+0.00005);
    return edge<=0.000016 || min(ray.end-tvw.x,tvw.x-ray.start)<=margin;
}
