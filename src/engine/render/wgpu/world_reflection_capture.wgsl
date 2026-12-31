// Reflection targets store unexposed linear HDR radiance; sampling never
// re-applies tone mapping, exposure or display conversion.
fn surface_reflection(in: VsOut, normal: vec3<f32>, view: vec3<f32>, water_reflectance: f32) -> vec3<f32> {
    if (!reflection_surface_enabled(material.reflection_mode, material.reflection_strength)) {
        return vec3<f32>(0.0);
    }
    let water = water_blend_pass && in.water_surface > 0.5;
    let ordinary = !water_blend_pass || in.water_surface <= 0.5;
    let weight = reflection_surface_weight(normal, view, material.roughness, !ordinary, water_reflectance);
    var sample_color = vec3<f32>(0.0);
    var combine = weight;
    if (material.reflection_mode > 1u) {
        let clip = environment.planar_matrix * vec4<f32>(in.world_position, 1.0);
        // The reference's projection, then the WebGPU texture-row convention:
        // the capture wrote NDC +Y into the target's first row, while GL's
        // framebuffer and texture rows both put NDC +Y last, so the vertical
        // axis of the sampled image is flipped relative to the reference.
        let gl_uv = clip.xy / max(clip.w, 1.0e-4) * 0.5 + 0.5;
        var uv = vec2<f32>(gl_uv.x, 1.0 - gl_uv.y);
        if (water) {
            // Project the change in reflected direction into this camera. Keep
            // the mean waterline fixed and bound distortion from local splashes.
            let delta = reflect(-view, normal) - reflect(-view, vec3<f32>(0.0, 1.0, 0.0));
            let shift = (camera.view_projection * vec4<f32>(delta, 0.0)).xy * vec2<f32>(0.085, -0.025);
            uv += clamp(shift, vec2<f32>(-0.012), vec2<f32>(0.012));
        }
        let inside = step(0.0, uv.x) * step(uv.x, 1.0) * step(0.0, uv.y) * step(uv.y, 1.0);
        let on_plane = reflection_plane_weight(environment.planar_plane, in.world_position);
        if (water) {
            // Reprojection may reveal a texel outside the last capture's
            // scissor or depth mask. Fill only its uncovered fraction from
            // the local probes. Captured black has full coverage.
            let image = textureSampleLevel(planar_map, reflection_sampler, uv, 0.0);
            let valid = inside * step(1.0e-4, clip.w);
            sample_color = image.rgb * valid;
            if (image.a * valid < 1.0) {
                let fallback = local_radiance(in.world_position, reflect(-view, normal), material.roughness,
                    probe_view.reflections[0], probe_view.reflections[1]);
                sample_color += fallback * (1.0 - image.a * valid);
            }
            return water_reflection_strength(material.reflection_strength) * weight * on_plane * sample_color;
        }
        // A rough surface reads a small disc around the projected point; a
        // polished one reads the single texel the plane projects to.
        let blur = planar_blur_radius(material.roughness);
        if (planar_uses_blur(blur)) {
            let offsets = planar_blur_offsets(blur);
            sample_color += textureSampleLevel(planar_map, reflection_sampler, uv + offsets[0], 0.0).rgb;
            sample_color += textureSampleLevel(planar_map, reflection_sampler, uv + offsets[1], 0.0).rgb;
            sample_color += textureSampleLevel(planar_map, reflection_sampler, uv + offsets[2], 0.0).rgb;
            sample_color += textureSampleLevel(planar_map, reflection_sampler, uv + offsets[3], 0.0).rgb;
            sample_color = planar_blur_average(sample_color);
        } else {
            sample_color = textureSampleLevel(planar_map, reflection_sampler, uv, 0.0).rgb;
        }
        // Only a fragment on (or very near) the mirror plane reflects.
        combine = combine * inside * on_plane;
    } else {
        let reflected = reflect(-view, normal);
        sample_color = local_radiance(in.world_position, reflected, material.roughness,
            probe_view.reflections[0], probe_view.reflections[1]);
    }
    let strength = select(material.reflection_strength, water_reflection_strength(material.reflection_strength), water);
    return strength * combine * sample_color;
}

// Eye-to-surface extinction through authored fog boxes. Slab clipping keeps
// work local to intersecting rays; four fixed Gauss quadrature samples retain
// horizontal softness and ground-height fade without a volume marching pass.
