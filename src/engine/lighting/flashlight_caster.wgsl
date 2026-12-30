// Only textured coverage needs a fragment stage. Opaque character
// fades are checked against the uploaded opacity before the draw.
fn flashlight_discard_cutout(alpha: f32, cutoff: f32) -> bool {
    return alpha < cutoff;
}

fn flashlight_discard_blend(alpha: f32) -> bool {
    // Straight transparent glass and water pass the beam. Fully covering
    // blend primitives still block.
    return alpha < 0.95;
}
