// Each instance covers one bounded part on the floor and the near faces
// of its cell. This entry uses the shadow group instead of the cubemaps.
@group(1) @binding(0) var<storage,read> casters: array<EntityReceiver>;
@group(1) @binding(2) var<storage,read> keys: array<EntityLight>;

const BLOB = 0u;
const BODY = 1u;
const SOLE = 2u;
// A fourth kind, the mesh of a foot, can project only onto the floor.

struct Shape {
    @location(0) a: vec4<f32>,
    @location(1) b: vec3<f32>,
    @location(2) receiver: u32,
    @location(3) p0: vec3<f32>, @location(4) p1: vec3<f32>,
    @location(5) p2: vec3<f32>, @location(6) p3: vec3<f32>,
    @location(7) p4: vec3<f32>, @location(8) p5: vec3<f32>,
    @location(9) p6: vec3<f32>, @location(10) p7: vec3<f32>,
    @location(11) p8: vec3<f32>, @location(12) p9: vec3<f32>,
    @location(13) kind: u32, @location(14) weight: f32,
    @location(15) joint: vec4<f32>,
};

struct Footprint {
    @builtin(position) clip: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) cuts: vec4<f32>,
    @location(2) @interpolate(flat) plane: vec4<f32>,
    @location(3) @interpolate(flat) colour: vec4<f32>,
    // Half length, radius, penumbra, mesh blend.
    @location(4) @interpolate(flat) shape: vec4<f32>,
    @location(5) @interpolate(flat) low: vec4<f32>,
    @location(6) @interpolate(flat) high: vec4<f32>,
    @location(7) @interpolate(flat) limit: vec4<f32>,
    @location(8) @interpolate(flat) rect: vec4<f32>,
    @location(9) @interpolate(flat) joint: vec4<f32>,
};

fn shadow_edges(p: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(p,vec2<f32>(p.x+p.y,p.x-p.y)*0.70710678);
}

@vertex
fn footprint(@builtin(vertex_index) i: u32, part: Shape) -> Footprint {
    var out: Footprint;
    out.clip = vec4<f32>(2.0,2.0,0.0,1.0);
    let face = i/6u;
    let actor = part.receiver;
    let wall = face!=0u;
    let blob = part.kind==BLOB;
    let sole = part.kind==SOLE;
    if face>casters[actor].count || (wall && part.kind!=BODY) {return out;}
    let centre = casters[actor].centre;
    let slot = casters[actor].index & 0x7fffffffu;
    let source = keys[slot].direction;
    let blocked = keys[slot].blocked;
    let span = casters[actor].span;
    let height = casters[actor].height;
    let distance_to_eye = max(0.01,distance(view.eye_scale.xyz,centre+vec3<f32>(0.0,height*0.5,0.0)));
    let pixels = height*view.eye_scale.w/distance_to_eye;
    let detail = select(0.0,smoothstep(36.0,108.0,pixels)*(1.0-smoothstep(11.0,23.0,distance_to_eye)),
                        casters[actor].detailed!=0u);
    let importance = detail*smoothstep(0.01,0.4,blocked.w);
    let mesh = smoothstep(145.0,330.0,pixels)*(1.0-smoothstep(3.0,6.0,distance_to_eye))*importance;
    var plane = vec4<f32>(0.0,1.0,0.0,centre.y);
    var a = part.a.xyz;
    var b = part.b;
    var radius = part.a.w;
    var softness = 0.014;
    var tint = vec3<f32>(1.0);
    var opacity = span.w;
    var refine = 0.0;
    var projection = vec3<f32>(0.0);
    if blob {
        radius = span.z;
        let directional = (1.0-importance)*blocked.w*smoothstep(0.0,0.25,source.y);
        let offset = -source.xz*min(1.45,height*0.62/max(0.28,source.y))*directional;
        a = centre;
        b = a+vec3<f32>(offset.x,0.0,offset.y);
        opacity *= part.weight*mix(0.39,0.11,detail)*mix(1.0,1.32,directional);
        tint = mix(tint,blocked.rgb,directional);
        softness = radius*0.68;
        radius *= 0.66;
    } else if sole {
        opacity *= 0.72*part.weight*detail;
        softness = radius*mix(0.85,0.40,part.weight);
        plane.w = a.y;
    } else {
        if importance<=0.001 {return out;}
        if wall {
            let edge = casters[actor].faces[face-1u];
            if edge.rect.x>=edge.rect.z {return out;}
            plane = vec4<f32>(edge.plane.x,0.0,edge.plane.y,edge.plane.z);
            out.rect = edge.rect;
        }
        let cosine = dot(plane.xyz,source.xyz);
        if cosine<0.075 {return out;}
        let gaps = vec2<f32>(dot(plane.xyz,a),dot(plane.xyz,b))-plane.w;
        let gap = (gaps.x+gaps.y)*0.5;
        if gap < -radius || min(gaps.x,gaps.y)>cosine*3.8+radius {return out;}
        projection = source.xyz/cosine;
        a -= projection*gaps.x;
        b -= projection*gaps.y;
        let travel = max(0.0,gap)/cosine;
        softness = 0.009 + travel*(0.023+0.14*min(source.w,0.42));
        opacity *= 0.83*importance*blocked.w*smoothstep(0.075,0.31,cosine)
                 *(1.0-smoothstep(2.4,3.8,travel))*smoothstep(-radius,0.01,gap);
        opacity *= min(1.0,radius/max(0.001,softness*0.52));
        tint = blocked.rgb;
        // Retain a small round bevel between sampled support points.
        refine = 0.82*mesh;
    }
    if opacity<0.004 || (radius+softness)*view.eye_scale.w < 0.32*distance_to_eye {return out;}
    let mid = (a+b)*0.5;
    let len = length(b-a);
    let fallback = select(vec3<f32>(1.0,0.0,0.0),vec3<f32>(0.0,1.0,0.0),wall);
    let u = select(fallback,(b-a)/max(0.0001,len),len>0.0001);
    let v = cross(plane.xyz,u);
    var half = vec2<f32>(len*0.5+radius,radius);
    if refine>0.0 {
        // The support of the projected convex mesh along eight outward
        // normals gives a soft polygon without rasterizing internal seams.
        let hull = array<vec3<f32>,10>(part.p0,part.p1,part.p2,part.p3,part.p4,
                                       part.p5,part.p6,part.p7,part.p8,part.p9);
        // A grazing, blended light can shear the width of an arm across
        // the entire gap to the torso. Project the posed axis exactly,
        // limiting only the wall shear across its thickness to 1:2.
        var depth_axis = plane.xyz;
        if wall {
            let bone = part.b-part.a.xyz;
            let along = bone*(dot(bone,plane.xyz)/max(1e-8,dot(bone,bone)));
            let slope = projection-plane.xyz;
            depth_axis = mix(along,plane.xyz,inverseSqrt(1.0+4.0*dot(slope,slope)));
        }
        let row_x = u-depth_axis*dot(projection,u);
        let row_y = v-depth_axis*dot(projection,v);
        let origin = (part.a.xyz+part.b)*0.5;
        out.low = vec4<f32>(1e6);
        out.high = vec4<f32>(-1e6);
        for (var k=0u;k<10u;k++) {
            let d = hull[k]-origin;
            let h = shadow_edges(vec2<f32>(dot(d,row_x),dot(d,row_y)));
            out.low = min(out.low,h);
            out.high = max(out.high,h);
        }
        half = max(half,max(-out.low.xy,out.high.xy));
    }
    if part.joint.w>0.0 {
        // Project the parent anchor in the same plane as the proximal end.
        let d = part.joint.xyz-a;
        let link = d-projection*dot(plane.xyz,d);
        let delta = vec2<f32>(dot(link,u),dot(link,v));
        out.joint = vec4<f32>(delta,1.0/max(1e-8,dot(delta,delta)),part.joint.w);
        half = max(half,abs(delta-vec2<f32>(0.5*len,0.0))+part.joint.w);
    }
    let corners = array<vec2<f32>,6>(vec2(-1.,-1.),vec2(1.,-1.),vec2(-1.,1.),
                                     vec2(-1.,1.),vec2(1.,-1.),vec2(1.,1.));
    out.local = corners[i%6u]*(half+softness);
    let point = mid+u*out.local.x+v*out.local.y;
    out.cuts = vec4<f32>(1.0);
    for (var k=0u;k<casters[actor].count;k++) {
        let cut = casters[actor].faces[k].plane;
        out.cuts[k] = dot(point.xz,cut.xy)-cut.z;
    }
    out.clip = view.clip_from_world*vec4<f32>(point,1.0);
    out.plane = plane;
    out.shape = vec4<f32>(0.5*len,radius,softness,refine);
    out.colour = vec4<f32>(tint*opacity,select(0.95,0.76,sole || blob));
    out.limit = vec4<f32>(centre.xz,casters[actor].reach,centre.y);
    return out;
}

@fragment
fn contact_shadow(in: Footprint) -> @location(0) vec4<f32> {
    if any(in.cuts<vec4<f32>(-0.0005)) {discard;}
    let pixel = vec2<i32>(in.clip.xy);
    let depth = textureLoad(depths,pixel,0);
    let n = receiver_normal(textureLoad(receivers,pixel,0).x);
    let p = reconstruct(in.clip.xy,depth,vec2<f32>(textureDimensions(depths)));
    let plane = in.plane;
    if depth>=1.0 || dot(n,plane.xyz)<0.72 || abs(dot(p,plane.xyz)-plane.w)>0.018 {discard;}
    if plane.y==0.0 {
        let uv = vec2<f32>(dot(p.xz,vec2<f32>(-plane.z,plane.x)),p.y);
        if any(uv<in.rect.xy) || any(uv>in.rect.zw) || p.y<in.limit.w {discard;}
    }
    let raw = textureLoad(opaque,pixel,0);
    if raw.a<0.0 {discard;}
    let d = vec2<f32>(max(abs(in.local.x)-in.shape.x,0.0),in.local.y);
    let capsule = length(d)-in.shape.y;
    let edges = shadow_edges(in.local);
    let outside = max(in.low-edges,edges-in.high);
    let polygon = max(max(outside.x,outside.y),max(outside.z,outside.w));
    var signed_distance = mix(capsule,polygon,in.shape.w);
    if in.joint.w>0.0 {
        let tip = in.local+vec2<f32>(in.shape.x,0.0);
        let t = saturate(dot(tip,in.joint.xy)*in.joint.z);
        signed_distance = min(signed_distance,length(tip-t*in.joint.xy)-in.joint.w);
    }
    let fade = smoothstep(0.0,0.22,in.limit.z-distance(p.xz,in.limit.xy));
    let coverage = fade*(1.0-smoothstep(-in.shape.z,in.shape.z,signed_distance));
    return vec4<f32>(raw.rgb*in.colour.rgb*(coverage*(1.0-raw.a*in.colour.w)),0.0);
}
