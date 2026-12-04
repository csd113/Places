enable wgpu_ray_query;

struct Ray {
    origin: vec4<f32>,
    direction_limit: vec4<f32>,
}

@group(0) @binding(0) var opaque_geometry: acceleration_structure;
@group(0) @binding(1) var<storage, read> rays: array<Ray>;
@group(0) @binding(2) var<storage, read_write> candidates: array<u32>;
@group(0) @binding(3) var<uniform> active_count: vec4<u32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let index = invocation.x;
    if index >= active_count.x {
        return;
    }
    let ray = rays[index];
    let limit = ray.direction_limit.w;
    candidates[index] = 0xffffffffu;
    if limit <= 0.0 {
        return;
    }
    var rq: ray_query;
    rayQueryInitialize(&rq, opaque_geometry,
        RayDesc(0u, 0xffu, 0.0, limit, ray.origin.xyz, ray.direction_limit.xyz));
    let progressed = rayQueryProceed(&rq);
    let intersection = rayQueryGetCommittedIntersection(&rq);
    if intersection.kind == RAY_QUERY_INTERSECTION_TRIANGLE {
        candidates[index] = intersection.primitive_index;
    }
}
