// Classification is restricted to static blended floors. Specialize every
// water branch out of opaque/cutout shading, avoiding its register cost there.
override water_blend_pass: bool = false;

// Water presentation inputs are private to this pipeline's camera binding.
// Only glass needs the inverse transform and the two pixel ratios.
struct WaterRipple { origin_bounds: vec4<f32>, profile: vec4<f32> };
struct WaterPresentation {
    inverse_view_projection: mat4x4<f32>,
    // Glass scene-to-drawable pixel ratio in x/w; water enable and ripple count in y/z.
    controls: vec4<f32>,
    ripples: array<WaterRipple, 8>,
};
@group(0) @binding(1) var<uniform> water_presentation: WaterPresentation;

fn water_composite(in: VsOut, view: vec3<f32>, scatter: vec3<f32>, reflection: vec3<f32>, alpha: f32, facing: f32, selected: u32) -> vec4<f32> {
    if (selected == 0u || alpha <= 0.0) { return vec4<f32>(scatter + reflection, alpha); }
    let node = caustics.nodes[selected - 1u];
    var thickness = (node.min.w - node.min.y) / max(abs(view.y), 0.12);
    if (camera.position.y < node.min.w) {
        thickness = distance(in.world_position, camera.position);
    }
    let reflectance = water_reflection_strength(material.reflection_strength) * facing;
    return water_body(scatter, reflection, reflectance, clamp(thickness, 0.0, 12.0), node.params.w, node.params.z);
}
