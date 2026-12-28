const PRIMARY_LOOKUP = false;
@group(0) @binding(10) var<storage,read_write> jobs: Queue;
var<workgroup> corners: array<ProbeCorner,32>;

// Four receivers per workgroup. Their eight corners are independent
// within a band. Sum in the serial order before choosing the next band
// so support thresholds and the direction of the fine guide stay intact.
@compute @workgroup_size(32)
fn support(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) lane: u32) {
    let tap = lane & 7u;
    let index = (group.x+group.y*SUPPORT_ROW)*4u+(lane>>3u);
    let dims = textureDimensions(receivers);
    let valid = index<min(SUPPORT_LIMIT,atomicLoad(&jobs.extended.size));
    let job = jobs.pixels[support_index(dims.x*dims.y,select(0u,index,valid))];
    let at = vec2<i32>(i32(job.x%dims.x),i32(job.x/dims.x));
    let sample = textureLoad(receivers,at,0);
    let p = bitcast<vec3<f32>>(sample.xyz);
    let axes = textureLoad(directions,at,0);
    let n = bitcast<vec3<f32>>(axes.xyz);
    let m = select(material_axis(axes.w),n,axes.w==0u);
    let grid = footprint_at(p,n,true,0.28);
    let outer = probe_coverage(p,true);
    var done = !valid || outer<=0.0;
    var result: Indirect;
    var local: Indirect;
    var missing = 0.0;
    var guide = vec3<f32>(0.0);
    var rejected = 0u;
    var coverage = 1.0;
    for (var start=0u; start<72u; start+=8u) {
        if !done {
            if start==8u || start==16u {
                done = result.weight>=0.014;
                coverage = 1.0-smoothstep(0.0,0.014,result.weight);
                if start==16u {
                    missing = coverage;
                    coverage = missing/3.0;
                }
            }
            if start==40u && result.weight>0.0 {
                guide = (p+(2.0/3.0)*guide/result.weight)/probe_step(probe_view,false)-PROBE_CENTER;
            }
            if start==48u {
                let available = result.weight+local.weight;
                done = available>=0.014;
                coverage = (1.0-smoothstep(0.0,0.014,available))/3.0;
                guide = p/probe_step(probe_view,false)+n*0.56-PROBE_CENTER;
            }
        }
        var term: ProbeCorner;
        if !done && (start!=8u || (rejected&(1u<<tap))!=0u) && (start!=40u || result.weight>0.0) {
            term = probe_corner(p,n,m,true,grid,start+tap,guide,coverage);
        }
        corners[lane] = term;
        workgroupBarrier();
        if !done {
            for (var k=0u; k<8u; k++) {
                let corner = corners[lane-tap+k];
                if start>=40u {
                    local = accumulate_corner(local,corner);
                } else {
                    rejected |= corner.rejected;
                    guide += corner.offset;
                    result = accumulate_corner(result,corner);
                }
            }
        }
        workgroupBarrier();
    }
    if tap==0u && valid {
        var coarse = finish_support(result,local,missing);
        coarse.energy *= outer;
        coarse.weight *= outer;
        let inner = probe_coverage(p,false);
        var energy = coarse.energy;
        if inner>0.0 {
            let fine = near_lighting(p,n,m,job.y);
            let confidence = smoothstep(0.0,fine_support(false),fine.weight);
            energy = blend_support(inner,fine,coarse,confidence).energy;
        }
        textureStore(answers,at,vec4<f32>(energy,-1.0));
    }
}
