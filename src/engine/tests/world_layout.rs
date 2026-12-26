//! Use the assembled production shader with the feature and instance paths.
use super::{Header, Light};
use crate::engine::render::wgpu::world::{EnvironmentUniform, world_shader_source};
use wgpu::naga::{
    TypeInner,
    valid::{Capabilities, ValidationFlags, Validator},
};

#[test]
fn live_world_layout_matches_host_and_both_instance_paths() -> Result<(), String> {
    for instanced in [false, true] {
        let source = world_shader_source(instanced);
        #[cfg(feature = "visual-diagnostics")]
        assert_eq!(source.matches("let visual_mode =").count(), 1);
        let module = wgpu::naga::front::wgsl::parse_str(&source)
            .map_err(|error| error.emit_to_string(&source))?;
        let _info = Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .map_err(|error| error.emit_to_string(&source))?;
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
            offset("Environment", "normal_model")?,
            std::mem::offset_of!(EnvironmentUniform, normal_model)
        );
    }
    Ok(())
}
