// Each instance covers one bounded part on the floor and the near faces
// of its cell. This entry uses the shadow group instead of the cubemaps.
@group(1) @binding(0) var<storage,read> casters: array<EntityReceiver>;
@group(1) @binding(2) var<storage,read> keys: array<EntityLight>;

const BLOB = 0u;
const BODY = 1u;
const SOLE = 2u;
// Kind 3 is the mesh of a foot. Rigid shapes store their centre in a/b
// and the three transformed half axes in p0..p2.
const BOX = 4u;
const CYLINDER = 5u;
const ELLIPSOID = 6u;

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
    // Half length, radius, penumbra, mesh blend. A negative w selects
    // rigid penumbra slope, centre width and negated maximum width.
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

fn band_normal(axis: vec2<f32>) -> vec2<f32> {
    let n = vec2<f32>(-axis.y,axis.x);
    return select(vec2<f32>(1.0,0.0),n*inverseSqrt(max(1e-12,dot(n,n))),dot(n,n)>1e-12);
}

fn rigid_bands(p: vec2<f32>, normals: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(p,dot(p,normals.xy),dot(p,normals.zw));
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
    let rigid = part.kind>=BOX;
    if face>casters[actor].count || (wall && part.kind!=BODY && !rigid) {return out;}
    let centre = casters[actor].centre;
    let slot = casters[actor].index & 0x7fffffffu;
    let source = keys[slot].direction;
    let blocked = keys[slot].blocked;
    let span = casters[actor].span;
    let height = casters[actor].height;
    let distance_to_eye = max(0.01,distance(view.eye_scale.xyz,centre+vec3<f32>(0.0,height*0.5,0.0)));
    let prop = casters[actor].detailed==2u;
    let size = select(height,max(span.y-span.x,span.z*2.0),prop);
    let pixels = size*view.eye_scale.w/distance_to_eye;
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
    var gap = 0.0;
    var magnification = 1.0;
    var inverse_depth = 0.0;
    if blob {
        radius = span.z;
        let directional = (1.0-importance)*blocked.w*smoothstep(0.0,0.25,source.y);
        let offset = -source.xz*min(1.45,height*0.62/max(0.28,source.y))*directional;
        a = centre;
        b = a+vec3<f32>(offset.x,0.0,offset.y);
        let contact = select(mix(0.39,0.11,detail),mix(0.39,0.025,importance),prop);
        opacity *= part.weight*contact*mix(1.0,1.32,directional);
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
        // Resolve parallax per rigid part with the same blended key as
        // the material. Bound magnification near the emitter or at grazing
        // angles, where no single perspective projection is reliable.
        var incoming = source.xyz;
        if prop {
            let anchor = vec3<f32>(centre.x,0.5*(span.x+span.y),centre.z);
            let middle = 0.5*(a+b);
            let inverse = keys[slot].span.z;
            let offset = source.xyz-(middle-anchor)*inverse;
            let distance = max(0.01,length(offset));
            incoming = offset/distance;
            let separation = dot(plane.xyz,middle)-plane.w;
            inverse_depth = min(inverse/max(0.1,dot(plane.xyz,offset)),0.8/max(0.1,separation));
            magnification += max(0.0,separation)*inverse_depth;
        }
        let cosine = dot(plane.xyz,incoming);
        if cosine<0.075 {return out;}
        let gaps = vec2<f32>(dot(plane.xyz,a),dot(plane.xyz,b))-plane.w;
        gap = (gaps.x+gaps.y)*0.5;
        if gap < -radius || min(gaps.x,gaps.y)>cosine*3.8+radius {return out;}
        projection = incoming/cosine;
        a -= projection*gaps.x;
        b -= projection*gaps.y;
        let travel = max(0.0,gap)/cosine;
        softness = 0.009 + travel*(0.023+0.14*min(source.w,0.42));
        if prop && !rigid {
            // Round links along a thin bend use the same capsule distance
            // as a limb. Expand both ends about the projected midpoint.
            let spread = (b-a)*(0.5*(magnification-1.0));
            a -= spread;
            b += spread;
            radius *= magnification;
            softness = 0.006+travel*(0.019+0.34*min(source.w,0.42));
        }
        opacity *= select(0.83,0.94,prop)*importance*blocked.w*smoothstep(0.075,0.31,cosine)
                 *(1.0-smoothstep(2.4,3.8,travel))*smoothstep(-radius,0.01,gap);
        opacity *= min(1.0,radius/max(0.001,softness*0.52));
        tint = blocked.rgb;
        // Retain a small round bevel between sampled support points.
        if !prop {refine = 0.82*mesh;}
    }
    if opacity<0.004 || (radius+softness)*view.eye_scale.w < 0.32*distance_to_eye {return out;}
    let mid = (a+b)*0.5;
    let len = length(b-a);
    let fallback = select(vec3<f32>(1.0,0.0,0.0),vec3<f32>(0.0,1.0,0.0),wall);
    var u = select(fallback,(b-a)/max(0.0001,len),len>0.0001);
    var v = cross(plane.xyz,u);
    var half = vec2<f32>(len*0.5+radius,radius);
    if rigid {
        let axes = mat3x3<f32>(part.p0,part.p1,part.p2);
        let depth = plane.xyz*axes;
        let x = part.p0-projection*depth.x;
        let y = part.p1-projection*depth.y;
        let z = part.p2-projection*depth.z;
        // Take the three projected edge directions at the centre of the box.
        // Align the quad with the longest and clip along the other two.
        let first = select(x,y,dot(y,y)>dot(x,x));
        let longest = select(first,z,dot(z,z)>dot(first,first));
        if part.kind==BOX && dot(longest,longest)>1e-10 {
            u = normalize(longest);
            v = cross(plane.xyz,u);
        }
        let row_x = (u-plane.xyz*dot(projection,u))*axes*magnification;
        let row_y = (v-plane.xyz*dot(projection,v))*axes*magnification;
        let ex = vec2<f32>(row_x.x,row_y.x);
        let ey = vec2<f32>(row_x.y,row_y.y);
        let ez = vec2<f32>(row_x.z,row_y.z);
        let second = select(ey,ex,dot(y,y)>dot(x,x));
        let third = select(ez,select(ex,ey,dot(y,y)>dot(x,x)),dot(z,z)>dot(first,first));
        out.joint = vec4<f32>(band_normal(second),band_normal(third));
        if part.kind!=BOX {out.joint = vec4<f32>(1.0,1.0,1.0,-1.0)*0.70710678;}
        let dx = rigid_bands(ex,out.joint);
        let dy = rigid_bands(ey,out.joint);
        let dz = rigid_bands(ez,out.joint);
        out.high = abs(dx)+abs(dy)+abs(dz);
        if part.kind==CYLINDER {out.high = sqrt(dx*dx+dy*dy)+abs(dz);}
        if part.kind==ELLIPSOID {out.high = sqrt(dx*dx+dy*dy+dz*dz);}
        out.low = -out.high;
        // Opposite corners have opposite depth offsets. Project each pair
        // about the light so the lower edge stays anchored at floor level
        // while the upper edge expands away from it.
        if part.kind==BOX && dot(abs(depth),vec3<f32>(inverse_depth))>0.005 {
            out.low = vec4<f32>(0.0);
            out.high = vec4<f32>(0.0);
            for (var k=0u;k<4u;k++) {
                let sy = select(-1.0,1.0,(k&1u)!=0u);
                let sz = select(-1.0,1.0,(k&2u)!=0u);
                let corner = dx+sy*dy+sz*dz;
                let t = clamp(dot(depth,vec3<f32>(1.0,sy,sz))*inverse_depth,-0.45,0.45);
                let front = corner/(1.0-t);
                let back = -corner/(1.0+t);
                out.low = min(out.low,min(front,back));
                out.high = max(out.high,max(front,back));
            }
        }
        half = max(-out.low.xy,out.high.xy);
        // Fit a linear depth gradient to the projected axes. A tall leg
        // should touch the floor sharply and soften towards its far end.
        let xx = dot(row_x,row_x);
        let yy = dot(row_y,row_y);
        let xy = dot(row_x,row_y);
        let slope = mat2x2<f32>(yy,-xy,-xy,xx)*vec2<f32>(dot(row_x,depth),dot(row_y,depth))
                  / max(1e-12,xx*yy-xy*xy);
        let rate = (0.019+0.34*min(source.w,0.42))*length(projection);
        softness = 0.006+rate*max(0.0,gap+dot(abs(depth),vec3<f32>(1.0)));
        out.shape = vec4<f32>(slope*rate,0.006+rate*gap,-softness);
    } else if refine>0.0 {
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
    if !rigid {out.shape = vec4<f32>(0.5*len,radius,softness,refine);}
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
    var signed_distance = 0.0;
    var softness = in.shape.z;
    if in.shape.w<0.0 {
        let bands = rigid_bands(in.local,in.joint);
        let outside = max(in.low-bands,bands-in.high);
        signed_distance = max(max(outside.x,outside.y),max(outside.z,outside.w));
        softness = clamp(dot(in.local,in.shape.xy)+in.shape.z,0.006,-in.shape.w);
    } else {
        let d = vec2<f32>(max(abs(in.local.x)-in.shape.x,0.0),in.local.y);
        let capsule = length(d)-in.shape.y;
        let edges = shadow_edges(in.local);
        let outside = max(in.low-edges,edges-in.high);
        let polygon = max(max(outside.x,outside.y),max(outside.z,outside.w));
        signed_distance = mix(capsule,polygon,in.shape.w);
        if in.joint.w>0.0 {
            let tip = in.local+vec2<f32>(in.shape.x,0.0);
            let t = saturate(dot(tip,in.joint.xy)*in.joint.z);
            signed_distance = min(signed_distance,length(tip-t*in.joint.xy)-in.joint.w);
        }
    }
    let fade = smoothstep(0.0,0.22,in.limit.z-distance(p.xz,in.limit.xy));
    let coverage = fade*(1.0-smoothstep(-softness,softness,signed_distance));
    let fraction = min(vec3<f32>(1.0),in.colour.rgb*(1.0-raw.a*in.colour.w));
    return vec4<f32>(raw.rgb*fraction*coverage,0.0);
}
