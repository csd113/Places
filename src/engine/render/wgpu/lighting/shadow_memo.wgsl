// Eight words per endpoint. Hold the full bit pattern of the position.
// Only cardinal axes have an exact three-bit representation. All other
// normals, including tilted surfaces, keep the ordinary lookup.
struct ShadowRecord {
    point: vec3<u32>,
    epoch_axis: u32,
    mask: ShadowMask,
};

const SHADOW_BLOCK = 4u;
const SHADOW_REUSE_RADIUS = 0.05;

// A moving view spends the same number of lookups as one stationary
// stripe. Clamp the last block for drawable sizes not divisible by four.
fn shadow_anchor(at: vec2<u32>, size: vec2<u32>) -> vec2<u32> {
    return min((at/SHADOW_BLOCK)*SHADOW_BLOCK+1u,size-1u);
}

// Adjacent blocks occupy adjacent records in the same layer. The next
// stationary view still requires an exact key before accepting a record.
fn shadow_index(at: vec2<u32>, size: vec2<u32>, blend: bool, spatial: bool) -> u32 {
    let base = select(0u,size.x*size.y,blend);
    if spatial {
        let columns = (size.x+SHADOW_BLOCK-1u)/SHADOW_BLOCK;
        let block = at/SHADOW_BLOCK;
        return base+block.y*columns+block.x;
    }
    return base+at.y*size.x+at.x;
}

fn shadow_key(n: vec3<f32>, epoch: u32) -> u32 {
    if epoch==0u || epoch>0x1fffffffu {return 0u;}
    let axis = exact_axis(n);
    return select(0u,(epoch<<3u) | axis,axis!=0u);
}
