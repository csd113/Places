// Eight words per endpoint. Hold the full bit pattern of the position.
// Only cardinal axes have an exact three-bit representation. All other
// normals, including tilted surfaces, keep the ordinary lookup.
struct ShadowRecord {
    point: vec3<u32>,
    epoch_axis: u32,
    mask: ShadowMask,
};

fn shadow_key(n: vec3<f32>, epoch: u32) -> u32 {
    if epoch==0u || epoch>0x1fffffffu {return 0u;}
    let axis = exact_axis(n);
    return select(0u,(epoch<<3u) | axis,axis!=0u);
}
