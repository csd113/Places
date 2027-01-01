// Same tiles, plane atlas and first-order RGB basis as world diffuse.
// Each group writes three anchors for one draw, shared across all views.
struct EntityReceiver {
    centre: vec3<f32>,
    index: u32,
    span: vec4<f32>,
};
struct EntityLight {
    span: vec4<f32>,
    bands: array<vec4<f32>,9>,
};
@group(0) @binding(0) var<uniform> view: ProbeView;
@group(0) @binding(1) var field: texture_2d<f32>;
@group(0) @binding(2) var plane_sampler: sampler;
@group(0) @binding(3) var<storage,read> entities: array<EntityReceiver>;
@group(0) @binding(4) var<storage,read_write> lighting: array<EntityLight>;

struct Bands {
    r: vec4<f32>, g: vec4<f32>, b: vec4<f32>, weight: f32,
};

fn gather_entity(p: vec3<f32>, outer: bool) -> Bands {
    var result: Bands;
    let size = probe_size(view,outer);
    let low = probe_minimum(view,outer);
    let q = p/probe_step(view,outer)-PROBE_CENTER;
    let base = vec3<i32>(floor(q));
    let t = fract(q);
    let extent = vec2<f32>(textureDimensions(field));
    for (var i=0; i<8; i++) {
        let side = vec3<i32>(i&1,(i>>1)&1,(i>>2)&1);
        let cell = base+side;
        if any(cell<low) || any(cell>=low+size) {continue;}
        let tile = probe_tile(view,cell,outer);
        let tag = textureLoad(field,tile+vec2<i32>(3,0),0);
        if tag.w<=0.0 || any(tag.xyz!=probe_tag(cell)) {continue;}
        let axes = select(1.0-t,t,side==vec3<i32>(1));
        var weight = axes.x*axes.y*axes.z;
        let d = p-probe_position(view,cell,outer);
        if dot(d,d)>0.000001 {
            // Fade contributions near the first blocker. Ambiguous corners
            // lose weight instead of falling back to a segment trace.
            let uv = (vec2<f32>(tile+PLANE_START)+floor(probe_oct(d)*16.0-0.5)+1.0)/extent;
            let x = textureGather(1,field,plane_sampler,uv);
            let y = textureGather(2,field,plane_sampler,uv);
            let z = textureGather(3,field,plane_sampler,uv);
            let margin = (1.0-x*d.x-y*d.y-z*d.z)*inverseSqrt(max(x*x+y*y+z*z,vec4<f32>(0.00001)));
            weight *= smoothstep(-0.002,0.055,min(min(margin.x,margin.y),min(margin.z,margin.w)));
        }
        result.r += weight*textureLoad(field,tile,0);
        result.g += weight*textureLoad(field,tile+vec2<i32>(1,0),0);
        result.b += weight*textureLoad(field,tile+vec2<i32>(2,0),0);
        result.weight += weight;
    }
    return result;
}

@compute @workgroup_size(3)
fn gather(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) anchor: u32) {
    let actor = entities[group.x];
    let index = actor.index;
    if anchor==0u {lighting[index].span = actor.span;}
    let h = mix(actor.span.x,actor.span.y,f32(anchor)*0.5);
    let p = vec3<f32>(actor.centre.x,h,actor.centre.z);
    var fine: Bands;
    var coarse: Bands;
    var blend = 0.0;
    if view.size_frame.x>0u && view.controls.x!=1u {
        fine = gather_entity(p,false);
        let cell = p/probe_step(view,false)-PROBE_CENTER;
        let border = min(cell-view.support[0][0].xyz,view.support[0][1].xyz-cell);
        blend = smoothstep(0.56,2.0,min(border.x,min(border.y,border.z)))*smoothstep(0.0,0.18,fine.weight);
        if blend<1.0 {coarse = gather_entity(p,true);}
    }
    // A diffuse-only receiver loses the primary term. Restore exposure
    // proportionally, with no ambient floor in unlit or unsupported cells.
    let near = 1.8*blend/max(fine.weight,0.08);
    let far = 1.8*(1.0-blend)/max(coarse.weight,0.08);
    let offset = anchor*3u;
    lighting[index].bands[offset] = fine.r*near+coarse.r*far;
    lighting[index].bands[offset+1u] = fine.g*near+coarse.g*far;
    lighting[index].bands[offset+2u] = fine.b*near+coarse.b*far;
}
