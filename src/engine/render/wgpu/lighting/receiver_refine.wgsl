struct Work {
    size: u32,
    dispatch: array<u32,3>,
    pixels: array<vec2<u32>>,
};
@group(0) @binding(10) var<storage,read_write> jobs: Work;

@compute @workgroup_size(64)
fn refine(@builtin(global_invocation_id) id: vec3<u32>, @builtin(num_workgroups) span: vec3<u32>) {
    let i = id.x+span.x*64u*id.y;
    if i>=jobs.size {return;}
    let job = jobs.pixels[i];
    let width = textureDimensions(receivers).x;
    let at = vec2<i32>(i32(job.x%width),i32(job.x/width));
    let sample = textureLoad(receivers,at,0);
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
    // Failures include rejected and invalid cells, absent from the mask.
    let response = masked_indirect(p,n,m,select(visible,256u,mode==6u),(sample.w & LOCAL_PROBES)!=0u);
    var answer = vec4<f32>(response.energy,-1.0);
    if mode>=4u && mode<=6u {
        answer = vec4<f32>(response.valid,response.age,response.failures,-1.0-response.weight);
    }
    textureStore(answers,at,answer);
}
