use wgpu::naga::{
    TypeInner,
    valid::{Capabilities, ValidationFlags, Validator},
};

#[test]
fn screen_and_cube_filters_validate_and_match_view_layout() -> Result<(), String> {
    for source in [
        super::SOURCE,
        include_str!("../lighting/reflections/filter.wgsl"),
    ] {
        let module =
            wgpu::naga::front::wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
        let _info = Validator::new(ValidationFlags::all(), Capabilities::default())
            .validate(&module)
            .map_err(|e| e.emit_to_string(source))?;
        if source == super::SOURCE {
            let size = module.types.iter().find_map(|(_, ty)| {
                if let TypeInner::Struct { span, members: _ } = ty.inner
                    && ty.name.as_deref() == Some("View")
                {
                    Some(u64::from(span))
                } else {
                    None
                }
            });
            assert_eq!(size, Some(super::VIEW_BYTES));
        }
    }
    Ok(())
}
