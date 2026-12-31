const PRIMARY_LOOKUP = false;
// A single lane can run the same ordered sampler directly. On Apple
// GPUs the cross-lane reductions cost more than they save on wide bands.
override separate_support: bool = true;
@group(0) @binding(10) var<storage,read_write> jobs: Queue;

@compute @workgroup_size(64)
fn refine(@builtin(global_invocation_id) id: vec3<u32>, @builtin(num_workgroups) span: vec3<u32>) {
    let i = id.x+span.x*64u*id.y;
    if i>=atomicLoad(&jobs.primary.size) {return;}
    let job = jobs.pixels[i];
    let width = textureDimensions(receivers).x;
    let at = vec2<i32>(i32(job.x%width),i32(job.x/width));
    let sample = textureLoad(receivers,at,0);
    dense_paths = (sample.w & DENSE_PATHS)!=0u;
    let p = bitcast<vec3<f32>>(sample.xyz);
    let axes = textureLoad(directions,at,0);
    let n = bitcast<vec3<f32>>(axes.xyz);
    let m = select(material_axis(axes.w),n,axes.w==0u);
    let step = probe_step(probe_view,false);
    let base = floor((p+n*step*0.56)/step-PROBE_CENTER);
    let start = (base+PROBE_CENTER)*step-p;
    let mode = probe_view.controls.x;
    var visible = job.y & 255u;
    var todo = (job.y>>8u) & 255u;
    while todo!=0u {
        let tap = firstTrailingBit(todo);
        todo &= todo-1u;
        let side = vec3<f32>((vec3<u32>(tap)>>vec3<u32>(0u,1u,2u)) & vec3<u32>(1u));
        let offset = start+side*step;
        let point = p+offset;
        if test_probe_path(p,n,point,point-receiver_to_probe(offset),vec3<i32>(base+side),false) {
            visible |= 1u<<tap;
        }
    }
    // The first pass enqueues at most one job per pixel. Even when the
    // shared table is full, retain the exact result for that pixel under
    // the same motion and pose checks as a primary hit. These words are
    // beyond the queue and exist only for eligible opaque receivers.
    let remember = job.y>>16u;
    if remember!=0u {
        let index = width*textureDimensions(receivers).y+2u*job.x+1u;
        let history = jobs.pixels[index].y;
        let bias = vec3<i32>((vec3<u32>(history>>16u)>>vec3<u32>(0u,2u,4u))&vec3<u32>(3u))-1;
        if all(vec3<i32>(base)==vec3<i32>(floor(p/step-PROBE_CENTER))+bias) {
            jobs.pixels[index].y = history | (remember<<8u) | (visible & remember);
        }
    }
    if water_visibility_only(sample.w) {
        publish_visibility(at,sample.xyz,n,visible);
        return;
    }
    let local_only = (sample.w & LOCAL_PROBES)!=0u;
    let area = width*textureDimensions(receivers).y;
    if separate_support && !local_only && arrayLength(&jobs.pixels)>area && (mode<4u || mode>6u) {
        // Without misses the primary pass already tried this exact mask.
        // Partial coverage always needs the support pass for the blend.
        if (job.y & 0xff00u)!=0u && probe_coverage(p,false)>=1.0 {
            let fine = near_lighting(p,n,m,visible);
            if fine.weight>=fine_support(false) {
                textureStore(answers,at,vec4<f32>(fine.energy,-1.0));
                return;
            }
        }
        let slot = atomicAdd(&jobs.extended.size,1u);
        if slot<SUPPORT_LIMIT {
            if slot==0u {
                jobs.extended.width = SUPPORT_ROW;
                jobs.extended.depth = 1u;
            }
            if slot%(SUPPORT_ROW*4u)==0u {
                atomicMax(&jobs.extended.height,slot/(SUPPORT_ROW*4u)+1u);
            }
            jobs.pixels[support_index(area,slot)] = vec2<u32>(job.x,visible);
            return;
        }
    }
    // Diagnostics, overflow and other views retain the serial sampler.
    let response = masked_indirect(p,n,m,select(visible,256u,mode==6u),local_only);
    let record = energy_slot(at,sample.w);
    if record!=0u {
        var guide = 1u;
        if sampled_guide.w!=0 {guide = support_cell(sampled_guide.xyz,false)+2u;}
        if guide<=65535u {save_energy(record,response.energy,axes.w,guide);}
    }
    var answer = vec4<f32>(response.energy,-1.0);
    if mode>=4u && mode<=6u {
        answer = vec4<f32>(response.valid,response.age,response.failures,-1.0-response.weight);
    }
    textureStore(answers,at,answer);
}
