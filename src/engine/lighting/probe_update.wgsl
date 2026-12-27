// Eight-by-eight stratification of the octahedron with its solid angle
// Jacobian. A complete set of directions is integrated per workgroup.
var<workgroup> red: array<vec4<f32>,64>;
var<workgroup> green: array<vec4<f32>,64>;
var<workgroup> blue: array<vec4<f32>,64>;
var<workgroup> quality: array<vec4<f32>,64>;

fn probe_direction(index: vec2<u32>, jitter: vec2<f32>) -> vec4<f32> {
    let uv = (vec2<f32>(index)+0.5+jitter)*0.25-1.0;
    var point = vec3<f32>(uv,1.0-abs(uv.x)-abs(uv.y));
    if point.z<0.0 {
        let xy = (1.0-abs(point.yx))*oct_sign(point.xy);
        point = vec3<f32>(xy,point.z);
    }
    let inv = inverseSqrt(dot(point,point));
    return vec4<f32>(point*inv,inv*inv*inv);
}

@compute @workgroup_size(64)
fn trace_probes(@builtin(workgroup_id) group: vec3<u32>,@builtin(local_invocation_index) lane: u32) {
    let job = updates.jobs[group.x];
    let view = updates.view;
    let outer = (job.w & 1) != 0;
    let tile = probe_tile(view,job.xyz,outer);
    let point = probe_position(view,job.xyz,outer);
    let work = vec2<i32>(i32(group.x%32u)*8,i32(group.x/32u)*12);
    let tag = textureLoad(history,tile+vec2<i32>(3,0),0);
    let prior = textureLoad(history,tile+vec2<i32>(4,0),0);
    // A switch changes irradiance, not the room's visibility. Only seed
    // coarse planes for a new cell, a changed caster or invalid history.
    let missing = tag.w<=0.0 || any(tag.xyz!=probe_tag(job.xyz)) || prior.x==0.0;
    let rebuild = missing || (u32(job.w)>>3u)!=0u;
    let reset = (job.w & 6)!=0 || rebuild;
    let coord = vec2<u32>(lane&7u,lane>>3u);
    // Each phase replaces exactly the same solid-angle samples on subsequent
    // circuits. Converged, stationary lighting cannot drift with the frame.
    let count = select(u32(prior.z),0u,reset);
    let phase = count & 7u;
    var jitter = (fract(vec2<f32>(0.7548777,0.5698403)*f32(phase)+0.5)-0.5)*0.72;
    if phase>=1u && phase<=4u {
        jitter = vec2<f32>(probe_subcell(phase))*0.5-0.25;
    }
    let direction = probe_direction(coord,jitter);
    let distance_limit = select(14.0,28.0,outer);
    let ray = Ray(point,0.001,direction.xyz,probe_reach(distance_limit,view.sky.rgb));
    let hit = trace_scene(ray,view.counts.xyz,0u);
    var radiance = vec3<f32>(0.0);
    var plane = vec3<f32>(0.0);
    var failure = 0.0;
    var embedded = 0.0;
    if hit.key.x==RAY_INVALID {
        failure = 1.0;
    } else if hit.key.x==RAY_MISS {
        radiance = view.sky.rgb * hit.params.w;
    } else if hit.params.x<=distance_limit {
        var surface = incident_surface(hit);
        if dot(surface.geometric,direction.xyz)>0.0 {
            surface.geometric = -surface.geometric;
            if hit.params.x<0.42 {embedded=1.0;}
        }
        if dot(surface.normal,surface.geometric)<0.0 {surface.normal = -surface.normal;}
        plane = probe_plane(hit.params.x,direction.xyz,surface.geometric);
        let position = point + direction.xyz*hit.params.x;
        radiance = incident_radiance(surface,position,job.w)*hit.params.w;
    }
    if !all(abs(radiance)<vec3<f32>(1.0e6)) {
        failure=1.0;
        radiance=vec3<f32>(0.0);
    }
    let depth = clamp(hit.params.x,0.0,distance_limit);
    if rebuild || (phase>=1u && phase<=4u) {
        textureStore(results,work+vec2<i32>(coord),vec4<f32>(min(dot(plane,plane),65504.0),plane));
    }
    // Cosine-convolved first-order radiance. The zeroth term is mean
    // radiance; the three directional terms are twice its first moments.
    let bounded = clamp(radiance,vec3<f32>(0.0),vec3<f32>(5.0));
    let basis = vec4<f32>(1.0,2.0*direction.xyz)*direction.w;
    red[lane] = bounded.x*basis;
    green[lane] = bounded.y*basis;
    blue[lane] = bounded.z*basis;
    quality[lane] = vec4<f32>(direction.w,embedded,failure,min(1.0,depth));
    workgroupBarrier();
    for (var half_count=32u; half_count>0u;half_count=half_count>>1u) {
        if lane<half_count {
            red[lane]+=red[lane+half_count];
            green[lane]+=green[lane+half_count];
            blue[lane]+=blue[lane+half_count];
            quality[lane]+=quality[lane+half_count];
        }
        workgroupBarrier();
    }
    if lane==0u {
        let q = quality[0];
        let classified = select(prior.x,select(0.0,1.0,q.y<19.0 && q.w>7.0),phase==0u);
        let valid = select(classified,0.0,q.z>=4.0);
        let bands = array<vec4<f32>,3>(red[0],green[0],blue[0]);
        let samples = min(8u,count+1u);
        for (var channel=0;channel<3;channel++) {
            let current = bands[channel]/max(q.x,0.001);
            let stratum = vec2<i32>(i32(phase),9+channel);
            textureStore(results,work+stratum,current);
            // Re-sum the short ring in f32 rather than repeatedly subtracting
            // half-precision history from the already rounded running total.
            var sum = current;
            for (var i = 0u; i < samples; i++) {
                if i != phase {sum += textureLoad(history,tile+probe_stratum(i32(i),channel),0);}
            }
            textureStore(results,work+vec2<i32>(channel,8),sum*(valid/f32(samples)));
        }
        let next = select(count+1u,8u,count>=15u);
        textureStore(results,work+vec2<i32>(3,8),vec4<f32>(probe_tag(job.xyz),probe_stamp(view)*valid));
        let publish_phase = select(f32(phase),-1.0,missing);
        textureStore(results,work+vec2<i32>(4,8),vec4<f32>(valid,q.z/64.0,f32(next),publish_phase));
    }
}
