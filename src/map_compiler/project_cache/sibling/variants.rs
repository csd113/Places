//! Prepared records required by the ordinary compiler's selected qualities.
use std::fs::File;

use crate::engine::level::LevelDef;
use crate::engine::lighting::LevelLighting;
use crate::engine::package::manifest::{Manifest, Variant};
use crate::engine::package::{PackageReader, world};
use crate::engine::quality::LightmapQuality;
use crate::engine::render::{self, MaterialRenderState};
use crate::map_compiler::{self as compiler, AssetInputs, BuildRequest, progress};

pub(super) fn verify(
    reader: &mut PackageReader<File>,
    request: &BuildRequest,
    manifest: &Manifest,
    level: &LevelDef,
    assets: &AssetInputs,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let fixture_indices = LevelLighting::prepared_static_fixtures(level);
    let materials =
        if request.capture_probes && request.variants.iter().any(|quality| !quality.is_off()) {
            Some(compiler::resolve_build_materials(
                level,
                assets.catalog(),
                assets.root(),
            )?)
        } else {
            None
        };
    for (variant, quality) in manifest.variants.iter().zip(&request.variants) {
        progress::check_cancelled()?;
        world::validate_playable_lighting(variant)?;
        let static_fixtures = if quality.is_off() {
            fixture_indices.as_slice()
        } else {
            &[]
        };
        verify_static_off(variant, static_fixtures)?;
        verify_irradiance(variant, *quality)?;
        let (points, recorded) = world::prepared::inspect_with(
            reader,
            manifest,
            variant,
            |mesh| {
                materials
                    .as_ref()
                    .filter(|_| !quality.is_off())
                    .map_or_else(Vec::new, |table| {
                        render::routing_from_mesh(
                            mesh,
                            &MaterialRenderState::from_table(table).reflections,
                            table.entries().len(),
                        )
                        .probe_points
                    })
            },
            |field, rooms| {
                compiler::probes::append_coverage_warnings(field, rooms, quality.name(), warnings);
            },
        )?;
        verify_captures(variant, &points, &recorded)?;
    }
    Ok(())
}

fn verify_static_off(variant: &Variant, expected: &[usize]) -> Result<(), String> {
    match &variant.entries.static_light_off {
        None if expected.is_empty() => Ok(()),
        Some(state) if !expected.is_empty() && state.fixtures == expected => Ok(()),
        _ => Err(format!(
            "{} Static-off state disagrees with the authored fixture list",
            variant.lightmap_quality
        )),
    }
}

fn verify_irradiance(variant: &Variant, quality: LightmapQuality) -> Result<(), String> {
    let atlas_expected = !quality.is_off() && variant.lightmap_failure.is_none();
    if variant.entries.lightmaps.is_some() != atlas_expected
        || variant.entries.irradiance.is_some() != atlas_expected
    {
        return Err(format!(
            "{} atlas or irradiance records are incomplete",
            quality.name()
        ));
    }
    Ok(())
}

fn verify_captures(
    variant: &Variant,
    points: &[[f32; 3]],
    positions: &[world::ProbePositions],
) -> Result<(), String> {
    let expected_edges = if points.is_empty() {
        &[][..]
    } else {
        &[render::PROBE_FACE_SIZE_FULL, render::PROBE_FACE_SIZE_MEDIUM]
    };
    if !variant
        .entries
        .probes
        .iter()
        .map(|probe| probe.face_edge)
        .eq(expected_edges.iter().copied())
    {
        return Err(format!(
            "{} reflection capture records disagree with the routing points",
            variant.lightmap_quality
        ));
    }
    for recorded in positions {
        if recorded.points != points
            || recorded.levels != render::ProbeFaceReadback::packaged_mip_levels(recorded.face_edge)
        {
            return Err("Reflection capture positions or mip count changed".into());
        }
    }
    Ok(())
}
