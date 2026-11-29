// Material coverage for the flashlight visibility-only pass. The render entry
// points supply opacity or sampled alpha; they do not decide who blocks.

fn flashlight_discard_opaque(opacity: f32) -> bool {
    return opacity < 0.5;
}

fn flashlight_discard_cutout(alpha: f32, cutoff: f32) -> bool {
    return alpha < cutoff;
}

fn flashlight_discard_blend(alpha: f32) -> bool {
    // Straight transparent glass and water pass the beam. Fully covering
    // blend primitives still block.
    return alpha < 0.95;
}
