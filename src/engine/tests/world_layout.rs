//! Use the assembled production shader with the feature and instance paths.
use super::{Header, Light};
use crate::engine::render::wgpu::{
    character::blend,
    decals,
    prop_instances::Instance,
    skinning, world,
    world::{EnvironmentUniform, WorldVertex, world_shader_source, world_vertex_layout},
};
use std::mem::offset_of;
use wgpu::naga::{Binding, Module, Scalar, ShaderStage, VectorSize};
use wgpu::naga::{
    TypeInner,
    valid::{Capabilities, ValidationFlags, Validator},
};

#[test]
fn live_world_layout_matches_host_and_both_instance_paths() -> Result<(), String> {
    for instanced in [false, true] {
        let source = world_shader_source(instanced);
        assert_eq!(
            source.matches("let visual_mode =").count(),
            usize::from(cfg!(feature = "visual-diagnostics"))
        );
        let module = validated(&source)?;
        check_vertex_inputs(&module, true)?;
        check_resources(&module, instanced, false);
        let passes = [
            world::WORLD_FRAGMENT_ENTRY,
            world::WORLD_FRAGMENT_ENTRY_RAW,
            world::WORLD_CUTOUT_FRAGMENT_ENTRY,
            world::WORLD_CUTOUT_FRAGMENT_ENTRY_RAW,
            world::WORLD_EMISSION_FRAGMENT_ENTRY,
            world::WORLD_EMISSION_CUTOUT_FRAGMENT_ENTRY,
            "fs_emission_blend",
            "fs_shadow",
            "fs_shadow_cutout",
            "fs_shadow_blend",
            "fs_receiver",
            "fs_receiver_cutout",
            "fs_probe",
            "fs_probe_main",
            "fs_probe_cutout",
            "fs_reflection",
            "fs_reflection_cutout",
        ];
        check_passes(&module, world::WORLD_VERTEX_ENTRY, &passes)?;
        if instanced {
            check_passes(&module, "vs_prop_instance", &passes)?;
            check_prop_instance(&module)?;
        }
        assert_eq!(
            module
                .entry_points
                .iter()
                .any(|entry| entry.name == "vs_prop_instance"),
            instanced
        );
        let layout = |name: &str| {
            module
                .types
                .iter()
                .find_map(|(_, ty)| {
                    if let TypeInner::Struct { span, ref members } = ty.inner
                        && ty.name.as_deref() == Some(name)
                    {
                        Some((span, members.as_slice()))
                    } else {
                        None
                    }
                })
                .ok_or_else(|| format!("missing WGSL struct {name}"))
        };
        let offset = |name, field: &str| {
            layout(name)?
                .1
                .iter()
                .find(|member| member.name.as_deref() == Some(field))
                .and_then(|member| usize::try_from(member.offset).ok())
                .ok_or_else(|| format!("missing WGSL field {name}.{field}"))
        };
        assert_eq!(
            usize::try_from(layout("LiveLight")?.0).ok(),
            Some(size_of::<Light>())
        );
        assert_eq!(
            offset("LiveLight", "flags")?,
            std::mem::offset_of!(Light, flags)
        );
        assert_eq!(
            offset("LiveLight", "focus")?,
            std::mem::offset_of!(Light, focus)
        );
        assert_eq!(
            offset("Lights", "cabin")?,
            std::mem::offset_of!(Header, cabin)
        );
        assert_eq!(offset("Lights", "items")?, size_of::<Header>());
        assert_eq!(
            usize::try_from(layout("Environment")?.0).ok(),
            Some(size_of::<EnvironmentUniform>())
        );
        assert_eq!(
            offset("Environment", "posed_root")?,
            std::mem::offset_of!(EnvironmentUniform, posed_root)
        );
        assert_eq!(
            offset("Environment", "local_probes")?,
            std::mem::offset_of!(EnvironmentUniform, local_probes)
        );
        assert_eq!(
            offset("Environment", "normal_model")?,
            std::mem::offset_of!(EnvironmentUniform, normal_model)
        );
    }
    Ok(())
}

// Naga validates entry points separately. Also check that each real
// pipeline can pair its vertex output with the selected fragment input.
fn check_passes(module: &Module, vertex: &str, passes: &[&str]) -> Result<(), String> {
    let output = module
        .entry_points
        .iter()
        .find(|e| e.stage == ShaderStage::Vertex && e.name == vertex)
        .and_then(|entry| entry.function.result.as_ref())
        .ok_or_else(|| format!("missing vertex output {vertex}"))?;
    for &pass in passes {
        let input = module
            .entry_points
            .iter()
            .find(|e| e.stage == ShaderStage::Fragment && e.name == pass)
            .and_then(|entry| entry.function.arguments.first())
            .ok_or_else(|| format!("missing fragment input {pass}"))?;
        assert_eq!(input.ty, output.ty, "{vertex} → {pass}");
    }
    Ok(())
}

fn check_prop_instance(module: &Module) -> Result<(), String> {
    use wgpu::naga::{AddressSpace, ArraySize, Binding, BuiltIn, StorageAccess};
    let instance = module
        .global_variables
        .iter()
        .find_map(|(_, var)| (var.name.as_deref() == Some("prop_instances")).then_some(var))
        .ok_or("missing prop_instances")?;
    assert_eq!(
        instance.space,
        AddressSpace::Storage {
            access: StorageAccess::LOAD
        }
    );
    let TypeInner::Array {
        base,
        size: ArraySize::Dynamic,
        stride,
    } = module.types[instance.ty].inner
    else {
        return Err("expected unbounded instance array".into());
    };
    let TypeInner::Struct { ref members, span } = module.types[base].inner else {
        return Err("expected PropInstance".into());
    };
    assert_eq!(stride, 144);
    assert_eq!(stride, span);
    assert_eq!(usize::try_from(stride).ok(), Some(size_of::<Instance>()));
    assert_eq!(Instance::FIELD_OFFSETS, [0, 64, 128, 140]);
    let matrix = TypeInner::Matrix {
        columns: VectorSize::Quad,
        rows: VectorSize::Quad,
        scalar: Scalar::F32,
    };
    let fields = [
        ("model", matrix.clone()),
        ("normal", matrix),
        (
            "tint",
            TypeInner::Vector {
                size: VectorSize::Tri,
                scalar: Scalar::F32,
            },
        ),
        ("rigid", TypeInner::Scalar(Scalar::U32)),
    ];
    assert_eq!(members.len(), fields.len());
    for ((field, offset), (name, ty)) in members.iter().zip(Instance::FIELD_OFFSETS).zip(fields) {
        assert_eq!(field.name.as_deref(), Some(name));
        assert_eq!(usize::try_from(field.offset).ok(), Some(offset));
        assert_eq!(module.types[field.ty].inner, ty);
    }
    let entry = module
        .entry_points
        .iter()
        .find(|e| e.name == "vs_prop_instance")
        .ok_or("no instance entry")?;
    assert!(entry.function.arguments.iter().any(|arg| matches!(
        arg.binding,
        Some(Binding::BuiltIn(BuiltIn::InstanceIndex))
    ) && module.types[arg.ty].inner
        == TypeInner::Scalar(Scalar::U32)));
    Ok(())
}

fn validated(source: &str) -> Result<Module, String> {
    let module =
        wgpu::naga::front::wgsl::parse_str(source).map_err(|error| error.emit_to_string(source))?;
    let _info = Validator::new(ValidationFlags::all(), Capabilities::default())
        .validate(&module)
        .map_err(|error| error.emit_to_string(source))?;
    Ok(module)
}

// Vertex buffer offsets are tightly packed. WGSL struct padding applies to
// storage and uniforms, not the vertex attributes matched by location here.
fn check_vertex_inputs(module: &Module, water: bool) -> Result<(), String> {
    let vector = |size| TypeInner::Vector {
        size,
        scalar: Scalar::F32,
    };
    let mut expected = vec![
        ("position", 0_u32, vector(VectorSize::Tri)),
        ("normal", 1, vector(VectorSize::Tri)),
        ("uv", 2, vector(VectorSize::Bi)),
        ("color", 3, vector(VectorSize::Quad)),
        ("tangent", 4, vector(VectorSize::Tri)),
        ("handedness", 5, TypeInner::Scalar(Scalar::F32)),
    ];
    if water {
        expected.push(("water_surface", 10, TypeInner::Scalar(Scalar::F32)));
    }
    let mut entries = 0_usize;
    for entry in module
        .entry_points
        .iter()
        .filter(|entry| entry.stage == ShaderStage::Vertex)
    {
        entries = entries.saturating_add(1);
        let input = entry
            .function
            .arguments
            .first()
            .ok_or("missing vertex input")?;
        let TypeInner::Struct { members, span: _ } = &module.types[input.ty].inner else {
            return Err("expected a vertex structure".into());
        };
        assert_eq!(members.len(), expected.len());
        for (member, (name, location, ty)) in members.iter().zip(&expected) {
            assert_eq!(member.name.as_deref(), Some(*name));
            assert!(
                matches!(member.binding, Some(Binding::Location { location: slot, interpolation: _, sampling: _, blend_src: None, per_primitive: false }) if slot == *location)
            );
            assert_eq!(&module.types[member.ty].inner, ty);
        }
    }
    assert!(entries > 0);
    Ok(())
}

fn check_resources(module: &Module, instanced: bool, decal: bool) {
    let mut slots = std::collections::BTreeMap::new();
    for (_, var) in module.global_variables.iter() {
        if let Some(binding) = &var.binding {
            assert!(
                slots
                    .insert((binding.group, binding.binding), var.name.as_deref())
                    .is_none()
            );
        }
    }
    let groups: std::collections::BTreeSet<_> = slots.keys().map(|&(group, _)| group).collect();
    assert_eq!(
        groups,
        (0..=if instanced { 5 } else { 4 })
            .filter(|&g| !decal || g != 2)
            .collect()
    );
    assert_eq!(
        slots.get(&(5, 0)),
        instanced.then_some(&Some("prop_instances"))
    );
    for (slot, name) in [
        (3, "world_geometry"),
        (4, "rigid_geometry"),
        (5, "actors"),
        (6, "posed_faces"),
        (8, "bodies"),
        (9, "posed_materials"),
        (10, "live_lights"),
        (12, "shadow_maps"),
        (13, "irradiance"),
    ] {
        assert_eq!(slots.get(&(4, slot)), Some(&Some(name)));
    }
    assert_eq!(slots.contains_key(&(4, 7)), !decal);
    assert_eq!(slots.contains_key(&(2, 0)), !decal);
    if !decal {
        for (binding, name) in [
            (4, "path_positions"),
            (5, "path_directions"),
            (6, "path_answers"),
        ] {
            assert_eq!(slots.get(&(0, binding)), Some(&Some(name)));
        }
    }
}

#[test]
fn packed_attributes_match_world_decals_blend_and_skin_writes() -> Result<(), String> {
    use wgpu::VertexFormat::{Float32, Float32x2, Float32x3, Float32x4};
    let layout = world_vertex_layout();
    assert_eq!(layout.step_mode, wgpu::VertexStepMode::Vertex);
    assert_eq!(layout.array_stride, 68);
    assert_eq!(size_of::<WorldVertex>(), 68);
    assert_eq!(size_of::<crate::engine::render::Vertex>(), 64);
    let attributes = [
        (0_u32, Float32x3, offset_of!(WorldVertex, position)),
        (1, Float32x3, offset_of!(WorldVertex, normal)),
        (2, Float32x2, offset_of!(WorldVertex, uv)),
        (3, Float32x4, offset_of!(WorldVertex, color)),
        (4, Float32x3, offset_of!(WorldVertex, tangent)),
        (5, Float32, offset_of!(WorldVertex, handedness)),
        (10, Float32, offset_of!(WorldVertex, water_surface)),
    ];
    assert_eq!(attributes.map(|a| a.2), [0, 12, 24, 32, 48, 60, 64]);
    assert_eq!(layout.attributes.len(), attributes.len());
    for (attribute, (location, format, offset)) in layout.attributes.iter().zip(attributes) {
        assert_eq!(attribute.shader_location, location);
        assert_eq!(attribute.format, format);
        assert_eq!(usize::try_from(attribute.offset).ok(), Some(offset));
    }
    let decals = validated(decals::DECAL_SHADER_SRC)?;
    check_vertex_inputs(&decals, false)?;
    check_resources(&decals, false, true);
    check_passes(
        &decals,
        decals::DECAL_VERTEX_ENTRY,
        &[
            decals::DECAL_FRAGMENT_ENTRY,
            decals::DECAL_FRAGMENT_ENTRY_RAW,
            decals::DECAL_BLEND_ENTRY,
            decals::DECAL_BLEND_ENTRY_RAW,
        ],
    )?;
    let blend = validated(&blend::shader_source().ok_or("BLEND splice failed")?)?;
    check_vertex_inputs(&blend, true)?;
    check_resources(&blend, false, false);
    check_passes(
        &blend,
        world::WORLD_VERTEX_ENTRY,
        &[
            world::WORLD_FRAGMENT_ENTRY,
            world::WORLD_FRAGMENT_ENTRY_RAW,
            "fs_probe",
            "fs_shadow_blend",
            "fs_emission_blend",
        ],
    )?;
    let skin = skinning::shader_source();
    let module = validated(&skin)?;
    check_skin_bindings(&module)?;
    assert!(skin.contains("const WORLD_VERTEX_WORDS: u32 = 17u;"));
    assert!(skin.contains("let offset = index * WORLD_VERTEX_WORDS;"));
    let writes: Vec<_> = skin
        .split(';')
        .map(str::trim)
        .filter(|s| s.starts_with("posed["))
        .collect();
    assert_eq!(
        writes,
        [
            "posed[offset] = position.x",
            "posed[offset + 1u] = position.y",
            "posed[offset + 2u] = position.z",
            "posed[offset + 3u] = normal.x",
            "posed[offset + 4u] = normal.y",
            "posed[offset + 5u] = normal.z"
        ]
    );
    Ok(())
}

fn check_skin_bindings(module: &Module) -> Result<(), String> {
    use wgpu::naga::{AddressSpace, ResourceBinding, StorageAccess};
    let deform = module
        .entry_points
        .iter()
        .find(|e| e.name == "deform" && e.stage == ShaderStage::Compute)
        .ok_or("missing skinning entry")?;
    assert_eq!(deform.workgroup_size, [64, 1, 1]);
    let read = StorageAccess::LOAD;
    assert_eq!(module.global_variables.len(), 3);
    for (name, binding, access, stride) in [
        ("bind_vertices", 0_u32, read, 64_u32),
        ("joints", 1, read, 64),
        ("posed", 2, read | StorageAccess::STORE, 4),
    ] {
        let (_, variable) = module
            .global_variables
            .iter()
            .find(|(_, var)| var.name.as_deref() == Some(name))
            .ok_or_else(|| format!("missing {name}"))?;
        assert_eq!(
            variable.binding,
            Some(ResourceBinding { group: 0, binding })
        );
        assert_eq!(variable.space, AddressSpace::Storage { access });
        let TypeInner::Array {
            stride: actual,
            base: _,
            size: wgpu::naga::ArraySize::Dynamic,
        } = module.types[variable.ty].inner
        else {
            return Err(format!("{name} must be a storage array"));
        };
        assert_eq!(actual, stride, "storage stride for {name}");
    }
    Ok(())
}
