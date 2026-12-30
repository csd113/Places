// Between views, discard metadata for toroidal slots that lost their
// owner. This includes unscheduled and empty cells. Coming back immediately
// must not sample an older visit while the new owner waits for an update.
@group(0) @binding(0) var<uniform> view: ProbeView;
@group(0) @binding(1) var pool: texture_storage_2d<rgba16float,write>;

@compute @workgroup_size(64)
fn scroll(@builtin(global_invocation_id) id: vec3<u32>) {
    let outer = id.y != 0u;
    let size = vec3<u32>(probe_size(view,outer));
    if id.x >= size.x*size.y*size.z { return; }
    let offset = vec3<u32>(id.x % size.x, (id.x / size.x) % size.y, id.x / (size.x*size.y));
    let old = view.previous[id.y].xyz;
    let cell = probe_minimum(view,outer) + vec3<i32>(offset);
    if all(cell >= old) && all(cell < old + vec3<i32>(size)) { return; }
    let tile = probe_tile(view,cell,outer);
    textureStore(pool,tile+vec2<i32>(3,0),vec4<f32>(0.0));
    textureStore(pool,tile+vec2<i32>(4,0),vec4<f32>(0.0));
    textureStore(pool,tile+vec2<i32>(5,0),vec4<f32>(0.0));
}
