// Probe rays routinely see behind the camera. Build a world-space list
// independently of the raster view. The final fallback outside the volume
// still evaluates every source whose extent could reach the hit.
@group(0) @binding(0) var<uniform> view: ProbeView;
@group(0) @binding(1) var<storage,read> sources: Lights;
@group(0) @binding(2) var<storage,read_write> membership: array<u32>;

@compute @workgroup_size(64)
fn assign_world(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = view.controls.yzw;
    let offset = id.x;
    let words = (view.clustered+31u)/32u;
    if offset >= size.x*size.y*size.z || id.y >= words {return;}
    let cell = vec3<u32>(offset%size.x,(offset/size.x)%size.y,offset/(size.x*size.y));
    let low = view.region.xyz + vec3<f32>(cell)*view.region.w;
    let high = low + view.region.w;
    var mask = 0u;
    for (var bit = 0u; bit<32u; bit++) {
        let index = id.y*32u+bit;
        if index>=view.clustered {break;}
        let light = sources.items[index];
        if light.flags.w==0u {continue;}
        let point = light.position_range.xyz;
        let radius = light.position_range.w + light.radiance_extent.w + 0.001;
        let drop = select(0.0,light.axis_v.w,(light.flags.z & 255u)==1u);
        let distance_to_cell = point-clamp(point,low,high+vec3<f32>(0.0,drop,0.0));
        if dot(distance_to_cell,distance_to_cell)<=radius*radius {mask |= 1u<<bit;}
    }
    membership[offset*words + id.y]=mask;
}
