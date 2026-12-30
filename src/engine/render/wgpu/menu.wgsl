// The sampled sRGB texture decodes to linear light. Only raw display targets
// need an explicit transfer function. The menu always owns the full drawable.
override display_target: bool = false;

@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var filtering: sampler;
@group(0) @binding(2) var<uniform> crop: vec4<f32>;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) across: f32,
};

@vertex
fn cover(@builtin(vertex_index) index: u32) -> Vertex {
    let corners = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(2.0, 0.0),
        vec2<f32>(0.0, 2.0)
    );
    let p = corners[index];
    var out: Vertex;
    out.position = vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    out.uv = (p - 0.5) * crop.xy + 0.5;
    out.across = p.x;
    return out;
}

@fragment
fn poster(vertex: Vertex) -> @location(0) vec4<f32> {
    let sample = textureSample(picture, filtering, vertex.uv);
    // The widest main-menu row reaches the middle of a 16:9 drawable.
    // Shade its whole width in linear light, including the muted footer.
    let shade = mix(0.095, 0.96, smoothstep(0.37, 0.81, vertex.across));
    let rgb = sample.rgb * sample.a * shade;
    if (display_target) {
        let low = rgb * 12.92;
        let high = 1.055 * pow(rgb, vec3<f32>(1.0 / 2.4)) - 0.055;
        return vec4<f32>(select(high, low, rgb <= vec3<f32>(0.0031308)), 1.0);
    }
    return vec4<f32>(rgb, 1.0);
}
