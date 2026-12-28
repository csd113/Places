// Eight-by-eight stratification of the octahedron with its solid angle
// Jacobian. A complete set of directions is integrated per workgroup.
var<workgroup> lighting: array<mat3x4<f32>,64>;
var<workgroup> reference: array<mat3x4<f32>,64>;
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

// Only the immutable intersection survives across frames. The switch
// scratch is separate. It lasts just until the second pass of the same
// submission, with identical rigid transforms, pose data and materials.
// World hits always have mesh and instance zero. Use those two words
// for the immutable part of the later bounce from that very surface.
struct FixedHit {
    params: vec4<f32>,
    row: u32,
    surface: u32,
    bounce: vec2<f32>,
};
struct ProbeIntersections {
    key: vec4<i32>,
    touched: atomic<u32>,
    hits: array<FixedHit,64>,
    switched: array<Hit,64>,
    // Unattenuated primary radiance and neighbour transmission. Both
    // are invariant between the switch prepass and its second bounce.
    primary_path: array<vec4<f32>,64>,
};
@group(0) @binding(13) var<storage,read_write> visible_hits: array<ProbeIntersections>;
var<workgroup> grant: u32;
var<workgroup> claimed_page: u32;

fn first_intersection(ray: Ray, job: vec4<i32>, phase: u32, lane: u32,
                      bounce: ptr<function,vec2<f32>>) -> Hit {
    let key = vec4<i32>(job.xyz,i32(phase+1u) | ((job.w&1)<<4u) | select(0,32,ray.end>28.0));
    let words = vec4<u32>(key);
    let hash = (words.x*0x8da6b343u)^(words.y*0xd8163841u)^(words.z*0xcb1ab31fu)^(words.w*0x9e3779b9u);
    let mixed=(hash^(hash>>16u))*0x7feb352du;
    if lane==0u && (job.w&4)!=0 {
        let stamp=updates.view.size_frame.w&65535u;
        let hint=mixed<<16u;
        // Nearby sites repeatedly compete for pages while bodies move.
        // An odd stride visits distinct pages. Prefer a possible match
        // over the oldest available page, then claim just the winner.
        let stride = (mixed>>8u)|1u;
        var oldest = 0u;
        var page = 0u;
        var before = 0u;
        for (var j=0u; j<8u; j++) {
            let index = ((mixed>>20u)+j*stride)&4095u;
            let old = atomicLoad(&visible_hits[index].touched);
            let age = (stamp-old)&65535u;
            if age==0u {continue;}
            let hinted = (old&0xffff0000u)==hint;
            if hinted || age>oldest {
                oldest = age;
                before = old;
                page = index;
                if hinted || old==0u {break;}
            }
        }
        // Neither the age nor the hash establishes identity. A failed
        // claim traces normally, and only the owner can inspect the key.
        if oldest>0u {
            let claim = atomicCompareExchangeWeak(&visible_hits[page].touched,before,hint|stamp);
            if claim.exchanged {
                grant = select(1u,2u,all(visible_hits[page].key==key));
                claimed_page = page;
                visible_hits[page].key = key;
            }
        }
    }
    workgroupBarrier();
    if grant==2u {
        let stored=visible_hits[claimed_page].hits[lane];
        *bounce=stored.bounce;
        return Hit(stored.params,vec4<u32>(stored.row,0u,0u,stored.surface));
    }
    return trace_mesh(ray,0u,0u,false);
}

@compute @workgroup_size(64)
fn trace_probes(@builtin(workgroup_id) group: vec3<u32>, @builtin(num_workgroups) groups: vec3<u32>,
                @builtin(local_invocation_index) lane: u32) {
    let view = updates.view;
    // One workgroup per probe plus seven for each complete update at
    // the front of the list. Each stratum writes to its own scratch texels.
    // A switch prepass covers only the switched prefix, one row per
    // stratum. Its publication precedes all subsequent history reads.
    let prepass = groups.y>1u;
    let extra = group.x>=view.counts.w || group.y>0u;
    let lane_group = group.x - min(group.x,view.counts.w);
    let index = select(group.x,lane_group/7u,group.x>=view.counts.w);
    let job = updates.jobs[index];
    let outer = (job.w & 1) != 0;
    let tile = probe_tile(view,job.xyz,outer);
    let point = probe_position(view,job.xyz,outer);
    let work = probe_work(index);
    let tag = textureLoad(history,tile+vec2<i32>(3,0),0);
    let prior = textureLoad(history,tile+vec2<i32>(4,0),0);
    // Newly occupied cells require a full set of initial planes.
    let missing = tag.w<=0.0 || any(tag.xyz!=probe_tag(job.xyz)) || prior.x==0.0;
    let rebuild = missing || (u32(job.w)>>3u)!=0u;
    let power = (job.w & 2)!=0;
    let moved = (job.w & 4)!=0;
    let complete = complete_probe(job.w);
    let reset = power || moved || rebuild;
    let republish = publish_all_planes(missing,complete,prior.z);
    let coord = vec2<u32>(lane&7u,lane>>3u);
    // Each phase replaces exactly the same solid-angle samples on subsequent
    // circuits. Converged, stationary lighting cannot drift with the frame.
    let count = select(u32(prior.z),0u,reset);
    let phase = select(select(count & 7u,1u+lane_group%7u,extra),group.y,prepass);
    var jitter = (fract(vec2<f32>(0.7548777,0.5698403)*f32(phase)+0.5)-0.5)*0.72;
    if phase>=1u && phase<=4u {
        jitter = vec2<f32>(probe_subcell(phase))*0.5-0.25;
    }
    let direction = probe_direction(coord,jitter);
    let distance_limit = select(14.0,28.0,outer);
    let ray = Ray(point,0.001,direction.xyz,probe_reach(distance_limit,view.sky.rgb));
    // Every complete power job is in the prefix dispatched twice, with
    // exactly the same site and direction. Each group owns a distinct
    // page. Initial seeding also uses rows of phases, but has no power bit.
    let switching = power && complete;
    let page = index*8u+phase;
    let write_plane = (phase>=1u && phase<=4u && (!complete || republish || rebuild))
        || (missing && !complete);
    var primary_path = vec4<f32>(0.0,0.0,0.0,-1.0);
    var hit: Hit;
    var fixed: Hit;
    var saved = vec2<f32>(0.0);
    if switching && !prepass {
        hit = visible_hits[page].switched[lane];
        primary_path = visible_hits[page].primary_path[lane];
    } else {
        fixed=first_intersection(ray,job,phase,lane,&saved);
        hit = trace_with_first(ray,view.counts.xyz,0u,fixed);
    }
    var incoming: Incident;
    var plane = vec3<f32>(0.0);
    var failure = 0.0;
    var embedded = 0.0;
    if hit.key.x==RAY_INVALID {
        failure = 1.0;
    } else if hit.key.x==RAY_MISS {
        let sky = view.sky.rgb * hit.params.w;
        incoming = Incident(sky,sky);
    } else if hit.params.x<=distance_limit {
        var surface = incident_surface(hit);
        if dot(surface.geometric,direction.xyz)>0.0 {
            surface.geometric = -surface.geometric;
            if hit.params.x<0.42 {embedded=1.0;}
        }
        if dot(surface.normal,surface.geometric)<0.0 {surface.normal = -surface.normal;}
        if write_plane {plane = probe_plane(hit.params.x,direction.xyz,surface.geometric);}
        let position = point + direction.xyz*hit.params.x;
        // Only the neighbour field changes after the switch publication.
        // Recheck its validity even if we can reuse the exact segment.
        let same = grant!=0u && all(hit.key==fixed.key) && all(hit.params.xyz==fixed.params.xyz);
        var bounce = select(vec2<f32>(0.0),saved,same);
        if !switching || prepass {
            primary_path = vec4<f32>(primary_radiance(surface,position),-1.0);
        }
        incoming = Incident(primary_path.xyz,primary_path.xyz);
        if !power || complete {
            var transmission = primary_path.w;
            incoming.total += min(surface.albedo,vec3<f32>(0.86))*
                previous_bounce(position,surface,outer,&transmission,&bounce);
            primary_path.w = transmission;
        }
        if same {saved=bounce;}
        incoming.primary *= hit.params.w;
        incoming.total *= hit.params.w;
    }
    if grant!=0u {
        visible_hits[claimed_page].hits[lane]=FixedHit(fixed.params,fixed.key.x,fixed.key.w,saved);
    }
    if switching && prepass {
        visible_hits[page].switched[lane] = hit;
        visible_hits[page].primary_path[lane] = primary_path;
    }
    if !all(abs(incoming.total)<vec3<f32>(1.0e6)) {
        failure=1.0;
        incoming=Incident();
    }
    let depth = clamp(hit.params.x,0.0,distance_limit);
    if write_plane {
        let pixel = vec2<i32>(coord);
        let area = select(pixel,pixel*2+probe_subcell(max(1u,phase)),complete);
        textureStore(results,work+area,vec4<f32>(min(dot(plane,plane),65504.0),plane));
    }
    // Cosine-convolved first-order radiance. The zeroth term is mean
    // radiance; the three directional terms are twice its first moments.
    let bounded = clamp(incoming.total,vec3<f32>(0.0),vec3<f32>(5.0));
    let basis = vec4<f32>(1.0,2.0*direction.xyz)*direction.w;
    if prepass && power {
        let first = clamp(incoming.primary,vec3<f32>(0.0),vec3<f32>(5.0));
        reference[lane] = mat3x4<f32>(first.x*basis,first.y*basis,first.z*basis);
    }
    lighting[lane] = mat3x4<f32>(bounded.x*basis,bounded.y*basis,bounded.z*basis);
    quality[lane] = vec4<f32>(direction.w,embedded,failure,min(1.0,depth));
    workgroupBarrier();
    for (var half_count=32u; half_count>0u;half_count=half_count>>1u) {
        if lane<half_count {
            lighting[lane]+=lighting[lane+half_count];
            quality[lane]+=quality[lane+half_count];
            if prepass && power {reference[lane]+=reference[lane+half_count];}
        }
        workgroupBarrier();
    }
    if lane==0u {
        let q = quality[0];
        let normalization = 1.0/max(q.x,0.001);
        var bands = lighting[0]*normalization;
        if prepass && power && !missing && phase < u32(prior.z) {
            let primary = reference[0]*normalization;
            for (var c=0;c<3;c++) {
                let previous = textureLoad(history,tile+probe_stratum(i32(phase),c),0);
                bands[c] = switched_bands(previous.x,primary[c],bands[c]);
            }
        }
        if complete {
            textureStore(results,work+vec2<i32>(8+i32(phase),16),vec4<f32>(q.z/64.0));
            if extra {
                for (var c=0;c<3;c++) {
                    textureStore(results,work+vec2<i32>(i32(phase),17+c),bands[c]);
                }
                return;
            }
        }
        let classified = select(prior.x,select(0.0,1.0,q.y<19.0 && q.w>7.0),phase==0u);
        let valid = select(classified,0.0,q.z>=4.0);
        let samples = min(8u,count+1u);
        for (var channel=0;channel<3;channel++) {
            let current = bands[channel];
            let stratum = vec2<i32>(i32(phase),17+channel);
            textureStore(results,work+stratum,current);
            // Re-sum the short ring in f32 rather than repeatedly subtracting
            // half-precision history from the already rounded running total.
            var sum = current;
            for (var i = 0u; i < samples; i++) {
                if i != phase {sum += textureLoad(history,tile+probe_stratum(i32(i),channel),0);}
            }
            textureStore(results,work+vec2<i32>(channel,16),sum*(valid/f32(samples)));
        }
        let next = select(count+1u,8u,count>=15u);
        textureStore(results,work+vec2<i32>(3,16),vec4<f32>(probe_tag(job.xyz),probe_stamp(view)*valid));
        let publish_phase = select(f32(phase),-1.0,republish);
        textureStore(results,work+vec2<i32>(4,16),vec4<f32>(valid,q.z/64.0,f32(next),publish_phase));
    }
}
