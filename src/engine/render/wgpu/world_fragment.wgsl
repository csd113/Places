
// This presentation-only gate retains collision, lighting, and package geometry.
// Testing the geometric normal also handles a sloped roof and its top backing.
override editor_ceiling_gate: bool = true;
// Only for opaque geometry or the water sheet that owns the prepass answer.
override resolved_indirect: bool = false;
override reflection_capture: bool = false;

var<private> receiver_answer: vec4<f32>;
@group(0) @binding(4) var path_positions: texture_2d<u32>;
@group(0) @binding(5) var path_directions: texture_2d<u32>;
@group(0) @binding(6) var path_answers: texture_2d<f32>;
@group(0) @binding(7) var<storage,read> saved_shadows: array<ShadowRecord>;

fn lookup_shadows(pixel: vec2<f32>, p: vec3<f32>, n: vec3<f32>) -> ShadowMask {
    // Body exclusions and diagnostics need the original live visibility,
    // including the weight of fully occluded lights.
    if arrayLength(&saved_shadows)<=1u || excluded_root()!=0u || camera.view_mode!=0.0 {
        return ShadowMask();
    }
    let size = textureDimensions(path_positions);
    let spatial = local_atlas && !reflection_capture && probe_view.previous[1].w==0;
    let index = shadow_index(vec2<u32>(pixel),size,water_blend_pass,spatial);
    let key = shadow_key(n,probe_view.shadow_version);
    if key!=0u && size.x>1u && index<arrayLength(&saved_shadows) {
        let prior = saved_shadows[index];
        if prior.epoch_axis==key {
            if spatial {
                let d = bitcast<vec3<f32>>(prior.point)-p;
                let distance2 = dot(d,d);
                if size.x>=6u && abs(dot(d,n))<=0.0002 && distance2<=SHADOW_RADII.z*SHADOW_RADII.z {
                    if distance2<=SHADOW_RADII.x*SHADOW_RADII.x {return prior.mask;}
                    let band = select(2u,1u,distance2<=SHADOW_RADII.y*SHADOW_RADII.y);
                    return saved_shadows[index+band].mask;
                }
            } else if all(prior.point==bitcast<vec3<u32>>(p)) {return prior.mask;}
        }
    }
    return ShadowMask();
}

fn local_probes() -> bool {
    return environment.local_probes!=0u || (material.flags & MATERIAL_FLAG_LOCAL_PROBES)!=0u;
}

// Keep the extended search for primary surfaces and full trilinear quality.
// Waves and captured views still test visibility at both grid resolutions.
fn local_support(water: bool) -> bool {
    return local_probes() || ((reflection_capture || water) && probe_view.fine_filter!=TRILINEAR);
}

fn pack_direction(normals: SurfaceNormals) -> vec4<u32> {
    let normal=normals.receiver;
    let uv = vec2<u32>(round(probe_oct(normals.material) * 65535.0));
    let code = select(max(uv.x | (uv.y << 16u),1u),0u,all(normals.material==normal));
    let direction = vec4<u32>(bitcast<vec3<u32>>(normal),code);
    return direction;
}

fn editor_ceiling_hidden(in: VsOut) -> bool {
    return editor_ceiling_gate && (material.flags & 8u) != 0u && (in.world_normal.y >= 0.0 ||
        dot(in.world_normal, camera.position - in.world_position) <= 0.0);
}

// Opaque colour and the selected water sheet own their receiver sample.
// Recover the authored normal without a second anisotropic texture read.
// Glass and intersecting layers still need their own full tangent frame.
fn shading_normals(in: VsOut, front: bool) -> SurfaceNormals {
    if resolved_indirect {
        let axes = textureLoad(path_directions,vec2<i32>(in.clip.xy),0);
        let n = bitcast<vec3<f32>>(axes.xyz);
        var m = n;
        if axes.w!=0u {m = material_axis(axes.w);}
        return SurfaceNormals(m,n,n);
    }
    return surface_normals(in,front);
}

// Wave and ripple slopes belong to the current fragment, never to the
// shared diffuse answer or its unperturbed receiver normal.
fn surface_finish(in: VsOut, front: bool, water: u32, normal: vec3<f32>) -> vec3<f32> {
    if water_blend_pass && water>0u {
        let node = caustics.nodes[water-1u];
        let slope = water_wave_slope(in.world_position.xz,node.motion,caustics.seconds)
            + water_local_slope(in.world_position,node.links.z);
        return normalize(normal+vec3<f32>(-slope.x,0.0,-slope.y)*select(-1.0,1.0,front));
    }
    return normal;
}

// The three RGB gradients already include the visible key. Evaluate their
// signed projection once, keeping a little bounce on the unlit side.
fn shade_entity(in: VsOut, base: vec3<f32>, normal: vec3<f32>, view: vec3<f32>, screen: bool) -> Shaded {
    let fill = vec3<f32>(in.entity_r.x,in.entity_g.x,in.entity_b.x);
    let slopes = mat3x3<f32>(in.entity_r.yzw,in.entity_g.yzw,in.entity_b.yzw);
    let projected = normal*slopes;
    // Scale the shaded hemisphere by the length of each (fill, slope)
    // vector. A strong backlight keeps its full angular gradient, while
    // weak gradients fade into the fill. At least 16% of the fill remains.
    let norm_sq = vec3<f32>(dot(in.entity_r,in.entity_r),dot(in.entity_g,in.entity_g),dot(in.entity_b,in.entity_b));
    let shaded_side = min(projected,vec3<f32>(0.0))*inverseSqrt(max(norm_sq,vec3<f32>(1e-10)));
    let ambient = fill*(1.0+0.84*shaded_side);
    let facing = max(projected,vec3<f32>(0.0));
    let pigment = lit_linear(base*material.albedo_tint.rgb,in.color.rgb,vec3<f32>(1.0),material.emission_vertex);
    let diffuse = pigment*(ambient+facing);
    let emission = surface_emission(in,base);
    let luma = vec3<f32>(0.2126,0.7152,0.0722);
    var sheen = vec3<f32>(0.0);
    let optics = direct_optics();
    if any(optics.rgb>vec3<f32>(0.0)) {
        // A broad and a tight reflection lobe share the same axis. Opposing
        // moments cancel without normalizing a vanishing light direction.
        let axis = slopes*luma;
        let alignment = saturate(dot(reflect(-view,normal),axis)*inverseSqrt(max(dot(axis,axis),1e-6)));
        let broad = alignment*alignment;
        let fourth = broad*broad;
        let eighth = fourth*fourth;
        let gloss = 1.0-optics.w;
        sheen = facing*optics.rgb*(mix(broad,eighth*eighth,gloss)*(2.0+6.0*gloss));
    }
    let fog = atmosphere(in.world_position);
    let weather = storm_transmission(camera.position,in.world_position);
    var result: Shaded;
    result.color = mix(storm_color(),mix(diffuse+sheen+emission,fog.rgb,fog.a),weather);
    if screen {
        // Reuse the preset's existing accessibility taps for joints and
        // creases. The primary, sheen, emission and fog get no extra shadow.
        let scattered = dot(luma,pigment*ambient)*weather*(1.0-fog.a);
        result.ambient_fraction = saturate(scattered/max(dot(luma,result.color),0.00001));
        // The signed HDR alpha keeps its AO magnitude while excluding
        // the actor itself from projected shadows, including at zero fill.
        result.ambient_fraction = -max(result.ambient_fraction,0.0001);
        result.receiver.x = pack2x16unorm(probe_oct(normal));
    }
    return result;
}

fn shade(in: VsOut, front_facing: bool, cutout: bool, screen: bool) -> Shaded {
    // Derivatives stay outside volume-dependent flow control. Transform fluid
    // metres into this material's actual world UV frame, preserving its tiling.
    let uv_dx = dpdx(in.uv); let uv_dy = dpdy(in.uv);
    let pos_dx = dpdx(in.world_position.xz); let pos_dy = dpdy(in.world_position.xz);
    // Select the authored plane once; normals, advection and optics share it.
    var selected_water = 0u;
    var uv = in.uv;
    if (water_blend_pass && in.water_surface > 0.5) {
        selected_water = water_surface_node_hinted(in.world_position, in.water_node_hint);
        if (selected_water > 0u) {
            let motion = caustics.nodes[selected_water - 1u].motion;
            let determinant = pos_dx.x * pos_dy.y - pos_dy.x * pos_dx.y;
            if any(motion.zw != vec2<f32>(0.0)) && abs(determinant) > 1.0e-12 {
                let travel = motion.zw * caustics.seconds;
                let coefficients = vec2<f32>(travel.x * pos_dy.y - travel.y * pos_dy.x, pos_dx.x * travel.y - pos_dx.y * travel.x) / determinant;
                uv -= uv_dx * coefficients.x + uv_dy * coefficients.y;
            }
            let phase = caustics.seconds * motion.x;
            uv += vec2<f32>(sin(phase * 0.73), sin(phase * 0.91)) * motion.y * 0.025;
        }
    }
    let base = textureSampleGrad(base_texture, base_sampler, uv, uv_dx, uv_dy);
    let base_linear = base.rgb;
    // The reference's alpha: texture x vertex-colour alpha x material opacity,
    // then the per-instance opacity. The instance factor is exactly 1.0 for
    // the static world and for every prop, so their alpha is unchanged.
    let alpha = base.a * in.color.a * material.opacity * environment.opacity;
    if (cutout && alpha < material.alpha_cutoff) {
        discard;
    }
    let normals = shading_normals(in, front_facing);
    // Resolved opaque captures match the clipped receiver depth exactly.
    // Forward layers still need the plane test at their own fragment depth.
    if reflection_capture && (!resolved_indirect || water_blend_pass)
        && dot(camera.clip_plane, vec4<f32>(in.world_position, 1.0)) < 0.0 { discard; }
    let normal = surface_finish(in,front_facing,selected_water,normals.material);
    let view = unit_direction_or_zero(camera.position - in.world_position);
    // The author can inspect pigment and relief in an unpowered room.
    // Keep cutout, alpha and cutaway coverage, with no indirect or SSR input.
    if camera.view_mode < 0.0 {
        if editor_ceiling_hidden(in) { discard; }
        var studio: Shaded;
        studio.alpha = alpha;
        let tint = in.color.rgb;
        studio.color = base_linear * material.albedo_tint.rgb * tint * inspection_light(normal,view);
        return studio;
    }
    if environment.entity_slot!=0u {
        var result = shade_entity(in,base_linear,normal,view,screen);
        result.alpha = alpha;
        return result;
    }
    var visibility_mask=256u;

    if water_blend_pass && resolved_indirect {
        receiver_answer = resolved_receiver(in.clip.xy);
    } else if water_blend_pass && textureDimensions(path_positions).x>1u {
        let pixel=vec2<i32>(in.clip.xy);
        let key=textureLoad(path_positions,pixel,0);
        let direction=textureLoad(path_directions,pixel,0);
        let same=all(key.xyz==bitcast<vec3<u32>>(in.world_position));
        if key.w==0x00800000u && probe_view.controls.x==0u {
            // The identical prepass left this sample uncovered. A helper
            // lane outside the visible primitive has no path to evaluate.
            // Other transparent layers over a covered pixel still trace.
            receiver_answer=vec4<f32>(0.0,0.0,0.0,-1.0);
        } else if in.water_surface>0.5 {
            if same && (key.w & WATER_RECEIVER)!=0u && all(direction.xyz==bitcast<vec3<u32>>(normals.receiver)) {
                // Only diffuse scatter can use the unperturbed surface.
                // Direct light, Fresnel and reflection stay live.
                let answer=resolved_receiver(in.clip.xy);
                if answer.w>0.0 {visibility_mask=u32(answer.w)-1u;}
                else {receiver_answer=answer;}
            }
        } else if same && (key.w & WATER_RECEIVER)==0u && all(direction==pack_direction(normals))
            && ((key.w & LOCAL_PROBES)!=0u)==local_support(false) {
            receiver_answer=resolved_receiver(in.clip.xy);
        }
    }
    let shadows = lookup_shadows(in.clip.xy,in.world_position,normals.receiver);
    let direct = direct_lighting(in.world_position, normals.receiver, normal, view, shadows);
    var indirect: Indirect;
    if receiver_answer.w<0.0 {
        indirect.energy = receiver_answer.xyz;
        indirect.valid = receiver_answer.x;
        indirect.age = receiver_answer.y;
        indirect.failures = receiver_answer.z;
        indirect.weight = -1.0-receiver_answer.w;
    } else if !resolved_indirect && (!screen || textureDimensions(path_answers).x<=1u) {
        indirect = masked_indirect(in.world_position,normals.receiver,normal,visibility_mask,
            local_support(water_blend_pass && in.water_surface>0.5));
    }
    let back = dot(normal, in.world_normal) < 0.0;
    let access = select(in.self_ambient.xz, in.self_ambient.yw, back);
    let body = mix(1.0, saturate(access.x), saturate(access.y));
    let incident = direct.diffuse + indirect.energy * body;
    var water_reflectance = 0.0;
    if (water_blend_pass && in.water_surface > 0.5) { water_reflectance = water_fresnel(normal, view); }
    let sheen = direct.specular;
    let local = screen && material.reflection_mode == 1u;
    var reflection = vec3<f32>(0.0);
    if !reflection_capture && !local && probe_view.controls.x != 1u {
        reflection = surface_reflection(in, normal, view, water_reflectance);
    }
    let emission = surface_emission(in, base_linear);
    var lit = lit_linear(base_linear * material.albedo_tint.rgb, in.color.rgb, incident, material.emission_vertex);
    let ribbed = (material.flags & MATERIAL_FLAG_RIBBED_GLASS) != 0u;
    let glass_optics = ribbed_glass_displacement_pixels > 0.0 && water_presentation.controls.x > 0.0
        && (ribbed || material.glass_frosting > 0.0);
    if (glass_optics) {
        // The milky veil follows the pane's incident light and shares its fog
        // and coverage. Transmission keeps the original straight-alpha weight.
        let diffuse_luma = dot(lit, vec3<f32>(0.2126, 0.7152, 0.0722));
        let veil = select(0.28 * material.glass_frosting, 0.18, material.glass_frosting < 0.0);
        lit += vec3<f32>(diffuse_luma * veil);
    }
    let modulation = caustic_modulation(in.world_position, direct.water, pos_dx*0.45, pos_dy*0.45, direct.focused);
    let focused = lit_linear(base_linear * material.albedo_tint.rgb, in.color.rgb, modulation, material.emission_vertex);
    let pigment = base_linear * material.uv_tint.rgb;
    let fluorescence = ultraviolet_response(in, direct.ultraviolet, pigment);
    let fog = atmosphere(in.world_position);
    let weather = storm_transmission(camera.position, in.world_position);
    let radiance = max(lit + focused, vec3<f32>(0.0)) + sheen + reflection + emission + fluorescence;
    var out: Shaded;
    out.color = mix(storm_color(), mix(radiance, fog.rgb, fog.a), weather);
    out.alpha = alpha;
    if screen {
        // Give contact occlusion only the indirect share of the pixel.
        // Store linear response in a perceptual encoding to retain low
        // authored strengths. Specular never receives diffuse occlusion.
        let transmission = weather * (1.0 - fog.a);
        let diffuse = lit_linear(base_linear * material.albedo_tint.rgb, in.color.rgb,
            indirect.energy * body, material.emission_vertex);
        let y = vec3<f32>(0.2126, 0.7152, 0.0722);
        out.ambient_fraction = saturate(dot(y, diffuse) * transmission / max(0.00001, dot(y, out.color)));
        if any(emission > vec3<f32>(0.0)) || any(fluorescence > vec3<f32>(0.0)) {
            out.ambient_fraction = -max(out.ambient_fraction,0.0001);
        }
        var response = vec3<f32>(0.0);
        if local {
            let weight = reflection_surface_weight(normal, view, material.roughness, false, 0.0);
            response = material.reflection_strength * (weight * transmission);
        }
        out.receiver = vec2<u32>(pack2x16unorm(probe_oct(normal)),
            pack4x8unorm(vec4<f32>(sqrt(saturate(response)), material.roughness)));
    }
    if (water_blend_pass && in.water_surface > 0.5 && water_presentation.controls.y > 0.5) {
        let water = water_composite(in, view, out.color - reflection, reflection, alpha, water_reflectance, selected_water);
        out.color = water.rgb;
        out.alpha = water.a;
    }
    if (glass_optics) {
        let rib = in.world_position.y / 0.085;
        let glass = glass_composite(in, normals.geometric, view, out.color, alpha, ribbed, rib, fwidth(rib));
        out.color = glass.rgb;
        out.alpha = glass.a;
    }
    if (editor_ceiling_hidden(in)) { discard; }
    return out;
}

struct ProbeOutput {
    @location(0) position: vec4<u32>,
    @location(1) direction: vec4<u32>,
};
fn probe_prepass(in: VsOut, front_facing: bool, cutout: bool, clip: bool) -> ProbeOutput {
    let normals = surface_normals(in,front_facing);
    let direction = pack_direction(normals);
    // Match shade's explicit gradients for the same cutout coverage.
    let color = textureSampleGrad(base_texture,base_sampler,in.uv,dpdx(in.uv),dpdy(in.uv));
    let alpha = color.a * in.color.a * material.opacity * environment.opacity;
    let water = water_blend_pass && in.water_surface>0.5;
    if water_blend_pass && (water || reflection_capture) && probe_view.controls.x!=0u {discard;}
    if clip && reflection_capture && dot(camera.clip_plane, vec4<f32>(in.world_position,1.0))<0.0 {discard;}
    if cutout && alpha < material.alpha_cutoff {discard;}
    if editor_ceiling_hidden(in) {discard;}
    let p = in.world_position;
    // Preserve depth, cutout coverage and normal maps for the colour pass.
    // Zero receiver normals skip both diffuse visibility and shadow classification.
    if environment.entity_slot!=0u {
        return ProbeOutput(vec4<u32>(0u),vec4<u32>(0u,0u,0u,max(1u,pack2x16unorm(probe_oct(normals.material)))));
    }
    let local = local_probes();

    let mask = select(0u,LOCAL_PROBES,local_support(water))
        | select(0u,DENSE_PATHS,local && in.clip.w>2.0) | select(0u,WATER_RECEIVER,water) | select(0u,BLEND_RECEIVER,water_blend_pass);
    let data = vec4<u32>(bitcast<vec3<u32>>(p),mask);
    return ProbeOutput(data,direction);
}
@fragment
fn fs_probe(in: VsOut,@builtin(front_facing) front_facing: bool) -> ProbeOutput {
    return probe_prepass(in,front_facing,false,true);
}
// A main-view opaque fragment has no reflection clip plane. Keep its
// receiver program free of discard so hidden surfaces can be rejected
// before gathering the visibility planes.
@fragment
fn fs_probe_main(in: VsOut,@builtin(front_facing) front_facing: bool) -> ProbeOutput {
    return probe_prepass(in,front_facing,false,false);
}
@fragment
fn fs_probe_cutout(in: VsOut,@builtin(front_facing) front_facing: bool) -> ProbeOutput {
    return probe_prepass(in,front_facing,true,true);
}

struct ScreenReceiver {
    @location(0) radiance: vec4<f32>,
    @location(1) material: vec2<u32>,
};

fn receiver_sample(sample: Shaded) -> ScreenReceiver {
    return ScreenReceiver(vec4<f32>(sample.color, sample.ambient_fraction), sample.receiver);
}

fn resolved_receiver(pixel: vec2<f32>) -> vec4<f32> {
    if textureDimensions(path_answers).x<=1u {return vec4<f32>(0.0);}
    let at = vec2<i32>(pixel);
    let answer = textureLoad(path_answers,at,0);
    if answer.w==SHARED_RECEIVER && probe_view.controls.x==0u {
        return textureLoad(path_answers,at & vec2<i32>(-2),0);
    }
    return answer;
}

@fragment
fn fs_receiver(in: VsOut, @builtin(front_facing) front_facing: bool) -> ScreenReceiver {
    receiver_answer = resolved_receiver(in.clip.xy);
    return receiver_sample(shade(in, front_facing, false, true));
}

@fragment
fn fs_receiver_cutout(in: VsOut, @builtin(front_facing) front_facing: bool) -> ScreenReceiver {
    receiver_answer = resolved_receiver(in.clip.xy);
    return receiver_sample(shade(in, front_facing, true, true));
}

// The opaque and translucent fragment stage for the sRGB surface (the direct
// path): output linear RGB for hardware encoding.
@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let shaded = shade(in, front_facing, false, false);
    return vec4<f32>(shaded.color, shaded.alpha);
}

// The alpha-tested fragment stage for the sRGB surface.
@fragment
fn fs_cutout(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let shaded = shade(in, front_facing, true, false);
    return vec4<f32>(shaded.color, shaded.alpha);
}

// The opaque and translucent fragment stage for a raw (non-sRGB) scene or
// reflection target: the reference's own framebuffer convention, written
// directly so blending, filtering and capture readbacks stay in linear light.
@fragment
fn fs_main_raw(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let shaded = shade(in, front_facing, false, false);
    return vec4<f32>(target_color(shaded.color), shaded.alpha);
}

// The alpha-tested fragment stage for a raw target.
@fragment
fn fs_cutout_raw(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let shaded = shade(in, front_facing, true, false);
    return vec4<f32>(target_color(shaded.color), shaded.alpha);
}

fn reflected(in: VsOut, front_facing: bool, cutout: bool) -> vec4<f32> {
    receiver_answer = resolved_receiver(in.clip.xy);
    let lit = shade(in, front_facing, cutout, false);
    // A pool capture uses alpha to distinguish shaded black from unopened
    // texels of its visibility mask. Only blended surfaces transmit light.
    return vec4<f32>(target_color(lit.color), select(1.0, lit.alpha, water_blend_pass));
}

@fragment
fn fs_reflection(in: VsOut,@builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    return reflected(in,front_facing,false);
}
@fragment
fn fs_reflection_cutout(in: VsOut,@builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    return reflected(in,front_facing,true);
}

// The emissive pass stores linear HDR radiance without a display curve.
fn emissive_only(in: VsOut, cutout: bool) -> vec4<f32> {
    if probe_view.controls.x >= 2u {return vec4<f32>(0.0);}
    let base = textureSample(base_texture, base_sampler, in.uv);
    let alpha = base.a * in.color.a * material.opacity * environment.opacity;
    if (cutout && alpha < material.alpha_cutoff) {
        discard;
    }
    // The returned alpha includes instance opacity; straight-alpha blending
    // scales bloom once. The attached-light term is deliberately absent here.
    let transmission = (1.0 - atmosphere(in.world_position).a) * storm_transmission(camera.position, in.world_position);
    let emission = surface_emission(in, base.rgb) * transmission * select(1.0, 0.0, camera.view_mode < 0.0);
    if (dot(camera.clip_plane, vec4<f32>(in.world_position, 1.0)) < 0.0) { discard; }
    if (editor_ceiling_hidden(in)) { discard; }
    return vec4<f32>(emission, alpha);
}

@fragment
fn fs_emission(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let emission = emissive_only(in, false);
    return vec4<f32>(emission.rgb, 1.0);
}

@fragment
fn fs_emission_cutout(in: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let emission = emissive_only(in, true);
    return vec4<f32>(emission.rgb, 1.0);
}

// Straight-alpha bloom composition uses the same coverage as the scene. A
// non-emitting translucent pane attenuates emission already drawn behind it.
@fragment
fn fs_emission_blend(in: VsOut) -> @location(0) vec4<f32> {
    return emissive_only(in, false);
}

// Read weather directly from uniform storage. Passing the complete shelter
// array by value makes Metal copy it into thread-private memory per fragment.
fn storm_density() -> f32 { return environment.storm.color_density.a; }
fn storm_color() -> vec3<f32> { return srgb_to_linear(environment.storm.color_density.rgb); }
fn storm_count() -> u32 { return environment.storm.count.x; }
fn storm_shelter(index: u32) -> StormShelter { return environment.storm.shelters[index]; }

fn linear_to_srgb(color: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(max(color, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055, color * 12.92, color <= vec3<f32>(0.0031308));
}

fn target_color(color: vec3<f32>) -> vec3<f32> {
    if (display_target) { return linear_to_srgb(color); }
    return color;
}


// Visibility-only entries use the same vertices, model matrices, texture UVs,
// material opacity and authored cutout threshold as the ordinary world pass.
@fragment
fn fs_shadow_cutout(in: VsOut) {
    let alpha = textureSample(base_texture, base_sampler, in.uv).a * in.color.a * material.opacity * environment.opacity;
    if (flashlight_discard_cutout(alpha, material.alpha_cutoff)) { discard; }
}

@fragment
fn fs_shadow_blend(in: VsOut) {
    let alpha = textureSample(base_texture, base_sampler, in.uv).a * in.color.a * material.opacity * environment.opacity;
    if (flashlight_discard_blend(alpha)) { discard; }
}


fn ordinary_fog_density() -> f32 { return environment.fog_density; }
fn ordinary_fog_region_count() -> u32 { return environment.fog_region_count; }
fn ordinary_fog_reference_y() -> f32 { return environment.fog_reference_y; }
fn ordinary_fog_height_gain() -> f32 { return environment.fog_height_gain; }
fn ordinary_fog_color() -> vec3<f32> { return environment.fog_color; }
fn ordinary_fog_region(index: u32) -> FogRegion { return environment.fog_regions[index]; }
