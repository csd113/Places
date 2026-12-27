//! Two primitives/three vertices protect exact material eligibility for BLEND
//! batching. Unlike ordering coverage this catches alpha/texture/mask conflicts
//! and shared vertices with incompatible emission. No GPU, assets or bake; <1 ms.
use super::vertex_emission;
use crate::engine::gltf::{PropModel, PropSubmesh, PropVertex};
use crate::engine::materials::{AlphaMode, MaterialAlpha, MaterialEmission, MaterialResponse};

#[test]
fn blend_batch_preserves_each_emission_and_refuses_incompatible_bindings() -> Result<(), String> {
    let shader = super::shader_source().ok_or("missing compatible BLEND shader")?;
    assert!(
        shader.contains("in.blend_emission"),
        "read each primitive's radiance"
    );
    assert!(
        !shader.contains("material.emission_color"),
        "the first actor's uniform must not colour other emitters"
    );
    let primitive = PropSubmesh {
        double_sided: false,
        response: MaterialResponse::default(),
        material: 0,
        texture: Some(0),
        emission: MaterialEmission::NONE,
        alpha: MaterialAlpha {
            mode: AlphaMode::Blend,
            ..MaterialAlpha::default()
        },
        first_index: 0,
        index_count: 3,
    };
    let mut face = primitive;
    face.first_index = 3;
    face.emission = MaterialEmission::new([0.03, 0.1, 0.12], 1.0);
    let mut model = PropModel {
        vertices: vec![
            PropVertex {
                pos: [0.0; 3],
                normal: None,
                uv: [0.0; 2],
                color: [1.0; 4]
            };
            6
        ],
        indices: vec![0, 1, 2, 3, 4, 5],
        submeshes: vec![primitive, face],
        ..PropModel::default()
    };
    let emission = vertex_emission(&model).ok_or("compatible emission-only difference")?;
    assert_eq!(
        emission.first(),
        Some(&[0.0; 3]),
        "nonemitter remains nonemitting"
    );
    assert_eq!(
        emission.last(),
        Some(&[0.03, 0.1, 0.12]),
        "face keeps its independent emission"
    );
    model.submeshes.get_mut(1).ok_or("face")?.texture = Some(1);
    assert!(
        vertex_emission(&model).is_none(),
        "different sheets must not batch"
    );
    let alpha_face = model.submeshes.get_mut(1).ok_or("face")?;
    alpha_face.texture = Some(0);
    alpha_face.alpha.opacity = 0.5;
    assert!(
        vertex_emission(&model).is_none(),
        "different material coverage must not batch"
    );
    let masked_face = model.submeshes.get_mut(1).ok_or("face")?;
    masked_face.alpha = primitive.alpha;
    masked_face.emission.mask = Some(0);
    assert!(
        vertex_emission(&model).is_none(),
        "masked emission keeps its ordinary bindings"
    );
    model.submeshes.get_mut(1).ok_or("face")?.emission.mask = None;
    *model.indices.get_mut(3).ok_or("face index")? = 0;
    assert!(
        vertex_emission(&model).is_none(),
        "one shared vertex cannot acquire two emissions"
    );
    Ok(())
}

// The dedicated BLEND inputs and front-facing builtin use the portable
// fragment input budget. Strip the opaque-only varying with either checkout
// line ending so all desktop backends can compile the pipeline.
#[test]
fn blend_shader_omits_opaque_varying_with_either_checkout_line_ending() -> Result<(), String> {
    let lf = crate::engine::render::wgpu::world::WORLD_SHADER_SRC.replace("\r\n", "\n");
    for source in [lf.clone(), lf.replace('\n', "\r\n")] {
        let compact = super::without_opaque_accessibility(&source)
            .ok_or("current BLEND shader splice must remain available")?;
        assert!(
            !compact.contains("self_ambient"),
            "opaque accessibility must not consume a BLEND fragment varying"
        );
    }
    Ok(())
}

#[test]
fn blend_pipeline_reads_the_actor_and_emission_stream() -> Result<(), String> {
    use wgpu::naga::{AddressSpace, Binding, Scalar, StorageAccess, TypeInner, VectorSize};
    let source = super::shader_source().ok_or("missing BLEND shader")?;
    let module = wgpu::naga::front::wgsl::parse_str(&source)
        .map_err(|error| error.emit_to_string(&source))?;
    let layout = super::vertex_layout();
    assert_eq!(layout.array_stride, 16);
    assert_eq!(size_of::<super::BlendVertex>(), 16);
    assert_eq!(
        layout.attributes,
        wgpu::vertex_attr_array![11 => Uint32, 12 => Float32x3]
    );
    let vertex = module
        .entry_points
        .iter()
        .find(|entry| entry.name == "vs_main")
        .ok_or("missing blend vertex entry")?;
    let locations: Vec<_> = vertex
        .function
        .arguments
        .iter()
        .filter_map(|arg| {
            if let Some(Binding::Location {
                location,
                interpolation: _,
                sampling: _,
                blend_src: None,
                per_primitive: false,
            }) = arg.binding
            {
                Some((location, &module.types[arg.ty].inner))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        locations,
        [
            (11, &TypeInner::Scalar(Scalar::U32)),
            (
                12,
                &TypeInner::Vector {
                    size: VectorSize::Tri,
                    scalar: Scalar::F32
                }
            )
        ]
    );
    let env = module
        .global_variables
        .iter()
        .find_map(|(_, var)| (var.name.as_deref() == Some("blend_environments")).then_some(var))
        .ok_or("missing per-actor environment")?;
    assert_eq!(
        env.binding.as_ref().map(|b| (b.group, b.binding)),
        Some((3, 0))
    );
    assert_eq!(
        env.space,
        AddressSpace::Storage {
            access: StorageAccess::LOAD
        }
    );
    let TypeInner::Array {
        base,
        stride,
        size: wgpu::naga::ArraySize::Dynamic,
    } = module.types[env.ty].inner
    else {
        return Err("expected an environment array".into());
    };
    assert_eq!(module.types[base].name.as_deref(), Some("Environment"));
    assert_eq!(
        usize::try_from(stride).ok(),
        Some(size_of::<
            crate::engine::render::wgpu::world::EnvironmentUniform,
        >())
    );
    assert!(!source.contains("self_ambient"));
    Ok(())
}

#[test]
fn each_blend_pass_selects_the_live_actor() -> Result<(), String> {
    let source = super::shader_source().ok_or("missing BLEND shader")?;
    assert_eq!(
        source.matches("let visual_mode =").count(),
        usize::from(cfg!(feature = "visual-diagnostics"))
    );
    for entry in [
        "fs_main",
        "fs_main_raw",
        "fs_probe",
        "fs_emission_blend",
        "fs_shadow_blend",
    ] {
        assert!(
            source
                .split_once(&format!("fn {entry}("))
                .and_then(|(_, signature)| signature.split_once('{'))
                .is_some_and(|(_, body)| body
                    .trim_start()
                    .starts_with("blend_actor = in.blend_actor;")),
            "missing actor selection in {entry}"
        );
    }
    Ok(())
}
