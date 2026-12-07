// Post shader: the fullscreen vertex stage shared by the two bloom blurs, the
// resolve and the plain present copy, and their fragment stages.
//
// Reproduces the reference's `PRESENT_VERTEX_SHADER_SRC`,
// `BLOOM_BLUR_FRAGMENT_SHADER_SRC` and `RESOLVE_FRAGMENT_SHADER_SRC`; every
// fragment entry point quotes the reference GLSL it reproduces. Two backend
// conventions differ and are spelled out where they are applied:
//
// * Colour space. Scene, emission and blur images hold linear HDR radiance.
//   Resolve adds bloom and applies exposure/shoulder before sRGB encoding.
//   The presented RGBA8 image holds encoded display values for the HUD and
//   readback; the surface copy preserves them through hardware encoding.
// * Coordinates. The reference's quad carries `(x, y)` in `[0, 1]` as both the
//   `present_matrix` input and the texture coordinate, on a bottom-up
//   framebuffer. WebGPU clips y-up but its framebuffer and texture rows are
//   top-down, so the same quad negates y for clip space: `v = 0` is the top row
//   of the source and lands at the top of the target.

struct PostParams {
    // The reference's `u_bloom_strength`.
    bloom_strength: f32,
    // The reference's `u_exposure`.
    exposure: f32,
    // The reference's `u_tone_knee`.
    tone_knee: f32,
    // The reference's `u_grade_saturation`.
    grade_saturation: f32,
    // The reference's `u_grade_contrast`.
    grade_contrast: f32,
    visual_style: f32,
    time: f32,
    crt_width: f32,
    crt_height: f32,
    // Explicit tail padding to match the 48-byte host uniform.
    _padding0: f32,
    _padding1: f32,
    _padding2: f32,
};

struct BlurParams {
    // One source texel in xy; z enables extraction on the first blur only.
    // One 16-byte uniform slot.
    texel: vec4<f32>,
};

// Group 0 is the pass's source image and sampler. The resolve and the present
// copy bind the scene target; the first blur pass binds the full-size emissive
// image, the second binds blur buffer A.
@group(0) @binding(0)
var source_texture: texture_2d<f32>;
@group(0) @binding(1)
var source_sampler: sampler;

// The resolve parameters. Unused by the blur and present entry points, so their
// pipelines do not declare the binding.
@group(0) @binding(2)
var<uniform> post: PostParams;

// The blurred emissive image the resolve adds back. Bound but not sampled when
// `post.bloom_strength` is zero, exactly like the reference's zero strength.
@group(0) @binding(3)
var bloom_texture: texture_2d<f32>;
@group(0) @binding(4)
var bloom_sampler: sampler;

// The blur step. Unused by the resolve and present entry points.
@group(0) @binding(5)
var<uniform> blur: BlurParams;

struct QuadOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// The fullscreen quad. `corner` is the reference `PRESENT_QUAD`'s `(x, y)` in
// `[0, 1]`; `present_matrix` mapped it to `[0, 1] -> [-1, 1]` on both axes, and
// the y term is negated here for WebGPU's top-down framebuffer and texture
// rows.
@vertex
fn vs_main(@location(0) corner: vec2<f32>) -> QuadOut {
    var out: QuadOut;
    out.uv = corner;
    out.clip = vec4<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    return out;
}

// The IEC 61966-2-1 transfer functions, exact inverses of the world shader's.
fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let low = c * 12.92;
    let high = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(high, low, c <= vec3<f32>(0.0031308));
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

fn fxaa_luma(color: vec3<f32>) -> f32 {
    let perceptual = sqrt(max(color, vec3<f32>(0.0)));
    return dot(perceptual, vec3<f32>(0.299, 0.587, 0.114));
}

@fragment
fn fs_fxaa(in: QuadOut) -> @location(0) vec4<f32> {
    let texel = vec2<f32>(1.0) / vec2<f32>(textureDimensions(source_texture));
    let uv = clamp(in.uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let northwest = fxaa_luma(textureSample(source_texture, source_sampler, uv + vec2<f32>(-1.0, -1.0) * texel).rgb);
    let northeast = fxaa_luma(textureSample(source_texture, source_sampler, uv + vec2<f32>(1.0, -1.0) * texel).rgb);
    let southwest = fxaa_luma(textureSample(source_texture, source_sampler, uv + vec2<f32>(-1.0, 1.0) * texel).rgb);
    let southeast = fxaa_luma(textureSample(source_texture, source_sampler, uv + vec2<f32>(1.0, 1.0) * texel).rgb);
    let middle = fxaa_luma(textureSample(source_texture, source_sampler, uv).rgb);
    let luma_min = min(middle, min(min(northwest, northeast), min(southwest, southeast)));
    let luma_max = max(middle, max(max(northwest, northeast), max(southwest, southeast)));
    if (luma_max - luma_min < max(0.0312, luma_max * 0.125)) {
        return vec4<f32>(textureSample(source_texture, source_sampler, uv).rgb, 1.0);
    }
    let luma_average = (northwest + northeast + southwest + southeast) * 0.25;
    let direction = vec2<f32>(
        -((northwest + northeast) - (southwest + southeast)),
        (northwest + southwest) - (northeast + southeast),
    );
    let reduce = 1.0 / (min(abs(direction.x), abs(direction.y)) + max((northwest + northeast + southwest + southeast) * 0.03125, 0.0078125));
    let offset = clamp(direction * reduce, vec2<f32>(-8.0), vec2<f32>(8.0)) * texel;
    let first = textureSample(source_texture, source_sampler, uv + offset * (1.0 / 3.0 - 0.5)).rgb;
    let second = textureSample(source_texture, source_sampler, uv + offset * (2.0 / 3.0 - 0.5)).rgb;
    let near = 0.5 * (first + second);
    let far = near * 0.5 + 0.25 * (
        textureSample(source_texture, source_sampler, uv - offset * 0.5).rgb
        + textureSample(source_texture, source_sampler, uv + offset * 0.5).rgb
    );
    return vec4<f32>(select(near, far, fxaa_luma(far) < luma_average), 1.0);
}

// Copy an already encoded presented image without another conversion.
@fragment
fn fs_present_raw(in: QuadOut) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(source_texture, source_sampler, in.uv).rgb, 1.0);
}

// The reference's plain presentation copy:
//
//     gl_FragColor = vec4(texture2D(u_scene, v_uv).rgb, 1.0);
//
// The presented image is raw display space and the surface is sRGB, so the one
// decode here cancels the hardware encode and preserves display bytes.
@fragment
fn fs_present(in: QuadOut) -> @location(0) vec4<f32> {
    let color = textureSample(source_texture, source_sampler, in.uv).rgb;
    return vec4<f32>(srgb_to_linear(color), 1.0);
}

// Extract the authored soft-knee emission before reducing its complete pixel
// footprint. Sampling one source row per destination loses thin emitters.
fn bloom_threshold(color: vec3<f32>) -> vec3<f32> {
    let peak = max(color.r, max(color.g, color.b));
    let soft = clamp(peak - 0.5, 0.0, 1.0);
    let contribution = max(peak - 1.0, soft * soft * 0.5);
    return color * contribution / max(peak, 1.0e-6);
}

@fragment
fn fs_prefilter(in: QuadOut) -> @location(0) vec4<f32> {
    let source_size = textureDimensions(source_texture);
    // The usual exact 4x reduction has unit coverage for every source texel.
    // Retain threshold-before-average and the same row-major sum, without
    // per-sample fractional coverage arithmetic. Odd sizes use the general path.
    if (all(source_size == vec2<u32>(blur.texel.xy) * 4u)) {
        let first = vec2<i32>(in.clip.xy) * 4;
        var sum = vec3<f32>(0.0);
        for (var y = 0; y < 4; y += 1) {
            for (var x = 0; x < 4; x += 1) {
                sum += bloom_threshold(textureLoad(source_texture, first + vec2<i32>(x, y), 0).rgb);
            }
        }
        return vec4<f32>(sum / 16.0, 1.0);
    }
    let scale = vec2<f32>(source_size) / blur.texel.xy;
    let lower = floor(in.clip.xy) * scale;
    let upper = min(lower + scale, vec2<f32>(source_size));
    let first = vec2<u32>(floor(lower));
    let end = min(vec2<u32>(ceil(upper)), source_size);
    var sum = vec3<f32>(0.0);
    // Quarter-edge targets bound each footprint to at most seven source texels
    // per axis, including odd and sub-four dimensions. Every edge is weighted.
    for (var y = first.y; y < end.y; y += 1u) {
        let wy = max(0.0, min(f32(y + 1u), upper.y) - max(f32(y), lower.y));
        for (var x = first.x; x < end.x; x += 1u) {
            let wx = max(0.0, min(f32(x + 1u), upper.x) - max(f32(x), lower.x));
            sum += bloom_threshold(textureLoad(source_texture, vec2<i32>(i32(x), i32(y)), 0).rgb) * wx * wy;
        }
    }
    return vec4<f32>(sum / (scale.x * scale.y), 1.0);
}

// Preserve the existing five-tap kernel and configured axis radii. The new
// prefilter has already applied the soft knee; never threshold this blur again.
fn bloom_source(uv: vec2<f32>) -> vec3<f32> {
    return textureSample(source_texture, source_sampler, uv).rgb;
}

@fragment
fn fs_blur(in: QuadOut) -> @location(0) vec4<f32> {
    let step0 = blur.texel.xy * 1.0;
    let step1 = blur.texel.xy * 2.0;
    var sum = bloom_source(in.uv) * 0.375;
    sum += (bloom_source(in.uv + step0) + bloom_source(in.uv - step0)) * 0.25;
    sum += (bloom_source(in.uv + step1) + bloom_source(in.uv - step1)) * 0.0625;
    return vec4<f32>(sum, 1.0);
}

// Exposure and the existing shoulder operate on linear HDR scene radiance.
// The grade remains a presentation-space choice. It is never stored in lightmaps.
fn resolve_color(in: QuadOut) -> vec3<f32> {
    var uv = in.uv;
    let size = vec2<f32>(textureDimensions(source_texture));
    if (post.visual_style > 2.5) {
        // Tape time-base error, chroma bleed and head switching. World resolution stays intact.
        uv.x += sin(uv.y * 28.0 + post.time * 1.6) * 0.0004;
        let head = smoothstep(0.972, 0.996, uv.y);
        let line = floor(uv.y * size.y);
        let tear = fract(sin(line * 12.9898 + floor(post.time * 24.0) * 78.233) * 43758.5453);
        uv.x += head * (0.0012 + 0.0020 * tear);
    }
    var color = textureSample(source_texture, source_sampler, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0))).rgb;
    if (post.visual_style > 2.5) {
        let shift = vec2<f32>(2.0 / size.x, 0.0);
        color.r = textureSample(source_texture, source_sampler, uv + shift).r;
        color.b = textureSample(source_texture, source_sampler, uv - shift).b;
    }
    if (post.bloom_strength > 0.0) {
        color += textureSample(bloom_texture, bloom_sampler, in.uv).rgb * post.bloom_strength;
    }
    color = max(color * post.exposure, vec3<f32>(0.0));
    // One common RGB scale preserves highlight hue instead of whitening channels.
    let peak = max(color.r, max(color.g, color.b));
    let above = max(peak - post.tone_knee, 0.0);
    let span = max(1.0 - post.tone_knee, 1.0e-3);
    let mapped = min(peak, post.tone_knee) + span * (above / (above + span));
    color *= mapped / max(peak, 1.0e-6);
    color = linear_to_srgb(color);
    let luma = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = mix(vec3<f32>(luma), color, post.grade_saturation);
    color = clamp((color - 0.5) * post.grade_contrast + 0.5, vec3<f32>(0.0), vec3<f32>(1.0));
    if (post.visual_style > 0.5 && post.visual_style < 1.5) {
        let scan = 0.92 + 0.08 * cos(in.uv.y * post.crt_height * 3.14159265);
        let mask = 0.96 + 0.04 * cos(in.uv.x * post.crt_width * 2.0943951 + vec3<f32>(0.0, 2.0943951, 4.1887902));
        let p = in.uv * 2.0 - 1.0;
        color *= scan * mask * (1.0 - 0.16 * dot(p * p, p * p));
    } else if (post.visual_style > 1.5 && post.visual_style < 2.5) {
        // Original display aesthetic: flatter highlights, warm ambient and restrained colour.
        let grey = dot(color, vec3<f32>(0.299, 0.587, 0.114));
        color = mix(vec3<f32>(grey), color, 0.78) * vec3<f32>(1.04, 1.0, 0.91);
        color = floor(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)) * 31.0 + 0.5) / 31.0;
    } else if (post.visual_style > 2.5) {
        let noise = fract(sin(dot(floor(in.uv * size), vec2<f32>(12.9898, 78.233)) + floor(post.time * 24.0)) * 43758.5453) - 0.5;
        let grey = dot(color, vec3<f32>(0.299, 0.587, 0.114));
        color = mix(vec3<f32>(grey), color, 0.68) * 0.94 + vec3<f32>(noise * 0.035);
    }
    return clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_resolve_raw(in: QuadOut) -> @location(0) vec4<f32> {
    return vec4<f32>(resolve_color(in), 1.0);
}

@fragment
fn fs_resolve(in: QuadOut) -> @location(0) vec4<f32> {
    return vec4<f32>(srgb_to_linear(resolve_color(in)), 1.0);
}

// Diagnostic identity presentation retains one linear-to-display conversion.
@fragment
fn fs_linear_present_raw(in: QuadOut) -> @location(0) vec4<f32> {
    return vec4<f32>(linear_to_srgb(max(textureSample(source_texture, source_sampler, in.uv).rgb, vec3<f32>(0.0))), 1.0);
}
