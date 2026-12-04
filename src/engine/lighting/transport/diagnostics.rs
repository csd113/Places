//! Opt-in offline stage images and exact visibility-caster reports.
//! Diagnostic files never replace a package's physical lighting solution.

mod cpu;
/// Explicit correctness oracle for the developer GPU query experiment.
pub mod gpu_oracle;
pub(super) use cpu::profile_cpu;

use std::cell::RefCell;
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::rtx_bake::{self, BakeBackend};
use super::{
    Chart, LightmapPatch, LightmapTexel, TransportReceiver, TransportScene, length, scale,
};
use crate::engine::lighting::lightmap::{LIGHTMAP_ATLAS_MAX_PAGES, LightmapPage, page_png_bytes};

/// Destination directory for compiler diagnostics. Use one directory per map
/// and quality variant, and `--force` to bypass a prepared-package cache hit.
pub const DUMP_ENV: &str = "PLACES_LIGHTING_DUMP_DIR";
const CPU_PROFILE_ENV: &str = "PLACES_SOLVER_CPU_PROFILE";
const GPU_PROBE_ENV: &str = "PLACES_SOLVER_GPU_PROBE";
const ATLAS_DUMP_ENV: &str = "PLACES_DUMP_LIGHTMAPS";

#[cfg(test)]
#[path = "../../tests/strict_metal_audits.rs"]
mod strict_metal_tests;

#[cfg(target_os = "macos")]
pub(crate) fn validate_bake_options(backend: BakeBackend) -> Result<(), String> {
    if let Some(option) = requested_cpu_diagnostic(backend, std::env::var_os) {
        return Err(format!(
            "required Metal Full bake cannot run CPU lighting diagnostic {option}"
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn requested_cpu_diagnostic(
    backend: BakeBackend,
    mut setting: impl FnMut(&'static str) -> Option<std::ffi::OsString>,
) -> Option<&'static str> {
    if backend != BakeBackend::MetalFullRequired {
        return None;
    }
    [
        DUMP_ENV,
        super::probe_audit::DUMP_ENV,
        CPU_PROFILE_ENV,
        GPU_PROBE_ENV,
    ]
    .into_iter()
    .find(|&name| setting(name).is_some())
    .or_else(|| {
        (setting(ATLAS_DUMP_ENV).as_deref() == Some(std::ffi::OsStr::new("1")))
            .then_some(ATLAS_DUMP_ENV)
    })
}

thread_local! {
    // Compiler scopes are installed before preparation and consumed on its
    // calling thread after worker joins. No process environment is mutated.
    static VARIANT_SCOPE: RefCell<Option<VariantDirectory>> = const { RefCell::new(None) };
}

struct VariantDirectory {
    quality: String,
    lighting: bool,
    probes: bool,
    backend: BakeBackend,
}

/// Restores the previous diagnostic scope when one compiler variant ends.
pub(crate) struct DumpScope(Option<VariantDirectory>);

impl Drop for DumpScope {
    fn drop(&mut self) {
        VARIANT_SCOPE.with(|scope| *scope.borrow_mut() = self.0.take());
    }
}

pub(crate) fn scope_variant(
    quality: crate::engine::quality::LightmapQuality,
    lighting: bool,
    probes: bool,
    backend: BakeBackend,
) -> DumpScope {
    DumpScope(VARIANT_SCOPE.with(|scope| {
        scope.borrow_mut().replace(VariantDirectory {
            quality: quality.name().to_string(),
            lighting,
            probes,
            backend,
        })
    }))
}

// The compiler's diagnostic scope outlives the hardware attempt and follows
// the variant into labeling and capture. The request also covers direct solves.
pub(super) fn cpu_audits_allowed() -> bool {
    !rtx_bake::strict_metal_active()
        && VARIANT_SCOPE.with(|scope| {
            scope
                .borrow()
                .as_ref()
                .is_none_or(|variant| variant.backend != BakeBackend::MetalFullRequired)
        })
}

pub(in crate::engine) fn atlas_dump_requested() -> bool {
    std::env::var(ATLAS_DUMP_ENV).as_deref() == Ok("1") && cpu_audits_allowed()
}

/// Selects a quality-scoped compiler directory, or the historical unscoped
/// directory for callers outside a compiler variant.
pub(crate) fn directory(environment: &str) -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os(environment)?);
    scoped_directory(&root, environment)
}

fn scoped_directory(root: &Path, environment: &str) -> Option<PathBuf> {
    if !cpu_audits_allowed() {
        return None;
    }
    VARIANT_SCOPE.with(|scope| {
        scope.borrow().as_ref().map_or_else(
            || Some(root.to_path_buf()),
            |variant| {
                let active = if environment == DUMP_ENV {
                    variant.lighting
                } else {
                    variant.probes
                };
                active.then(|| root.join(&variant.quality))
            },
        )
    })
}

/// Contiguous scene triangle IDs belonging to one architecture range or model
/// batch. Hit triangle coordinates distinguish instances within that batch.
#[derive(Debug, Serialize)]
pub struct CasterRange {
    pub first: usize,
    pub end: usize,
    pub owner: String,
}

#[derive(Deserialize)]
struct RequestedRay {
    origin: [f32; 3],
    direction: [f32; 3],
    #[serde(default)]
    max_distance: Option<f32>,
}

#[derive(Serialize)]
struct CasterHit<'a> {
    origin: [f32; 3],
    direction: [f32; 3],
    distance: Option<f32>,
    triangle: Option<usize>,
    owner: Option<&'a str>,
    corners: Option<[[f32; 3]; 3]>,
    geometric_normal: Option<[f32; 3]>,
    /// Straight alpha throughput along the requested segment; water depth is
    /// a separate receiver attenuation, rather than an alpha surface blocker.
    surface_transmittance: f32,
    /// Existing vertical water-depth extinction at a finite segment's endpoint.
    /// This is receiver attenuation, not absorption along the traced segment.
    receiver_water_attenuation: Option<[f32; 3]>,
}

/// Whether the opt-in compiler dump is requested.
#[must_use]
pub fn enabled() -> bool {
    directory(DUMP_ENV).is_some()
}

/// Writes triangle ownership and reports precisely which opaque triangle first
/// blocks each requested ray. `PLACES_LIGHTING_RAYS` names a JSON ray-list file.
///
/// # Errors
/// Reports invalid/oversized ray input or filesystem failures; the caller logs
/// diagnostic failures without changing the bake.
pub fn dump_scene(scene: &TransportScene, owners: &[CasterRange]) -> Result<(), String> {
    let Some(dump_path) = directory(DUMP_ENV) else {
        return Ok(());
    };
    let rays = requested_rays()?;
    let hits = rays
        .iter()
        .map(|ray| {
            let direction = scale(ray.direction, 1.0 / length(ray.direction));
            let hit = scene
                .intersect(ray.origin, direction)
                .filter(|(distance, _)| ray.max_distance.is_none_or(|limit| *distance < limit));
            let triangle = hit.and_then(|(_, index)| scene.triangles.get(index));
            CasterHit {
                origin: ray.origin,
                direction,
                distance: hit.map(|(distance, _)| distance),
                triangle: hit.map(|(_, index)| index),
                owner: hit.and_then(|(_, index)| {
                    owners
                        .iter()
                        .find(|range| range.first <= index && index < range.end)
                        .map(|range| range.owner.as_str())
                }),
                corners: triangle
                    .map(|hit_triangle| [hit_triangle.p0, hit_triangle.p1, hit_triangle.p2]),
                geometric_normal: triangle.map(|hit_triangle| hit_triangle.normal),
                surface_transmittance: ray.max_distance.map_or_else(
                    || {
                        let (blocker, transmission) =
                            scene.intersect_transport(ray.origin, direction);
                        if blocker.is_some() { 0.0 } else { transmission }
                    },
                    |distance| {
                        scene.transmittance(
                            ray.origin,
                            super::add(ray.origin, scale(direction, distance)),
                        )
                    },
                ),
                receiver_water_attenuation: ray.max_distance.map(|distance| {
                    scene.attenuation_at(super::add(ray.origin, scale(direction, distance)))
                }),
            }
        })
        .collect::<Vec<_>>();
    write_json(&dump_path, "caster-ranges.json", &owners)?;
    let mut alpha_classes = [0_usize; 3];
    for (triangle, material) in scene.triangles.iter().zip(&scene.surface_alpha) {
        if triangle.transmissive {
            continue;
        }
        let index = material
            .as_ref()
            .map_or(0, |surface| match surface.alpha.mode {
                crate::engine::materials::AlphaMode::Opaque => 0,
                crate::engine::materials::AlphaMode::Cutout => 1,
                crate::engine::materials::AlphaMode::Blend => 2,
            });
        if let Some(count) = alpha_classes.get_mut(index) {
            *count = count.saturating_add(1);
        }
    }
    write_json(
        &dump_path,
        "alpha-summary.json",
        &serde_json::json!({
            "opaque_triangles": alpha_classes.first().copied().unwrap_or(0),
            "cutout_triangles": alpha_classes.get(1).copied().unwrap_or(0),
            "blend_triangles": alpha_classes.get(2).copied().unwrap_or(0),
            "water_surface_triangles": scene.triangles.iter().filter(|triangle| triangle.transmissive).count(),
            "meaning": "Opaque blocks; cutout tests level-zero bilinear numeric coverage against cutoff; blend multiplies straight neutral throughput by one minus coverage. Water transmits at its surface and keeps separate volume depth attenuation. No refraction or coloured transmission."
        }),
    )?;
    let emitters = scene
        .emitters
        .iter()
        .enumerate()
        .map(|(index, emitter)| {
            (
                index,
                emitter.position,
                emitter.color,
                emitter.intensity,
                emitter.range,
            )
        })
        .collect::<Vec<_>>();
    write_json(&dump_path, "emitters.json", &emitters)?;
    write_json(&dump_path, "caster-rays.json", &hits)
}

pub(super) fn dump_components(
    scene: &TransportScene,
    charts: &[(LightmapPatch, Chart)],
    receivers: &[TransportReceiver],
    taps: u8,
) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    if let Some(dump_path) = directory(DUMP_ENV) {
        let pitches = (0..charts.len())
            .map(|index| scene.chart_sample_pitch(index))
            .collect::<Vec<_>>();
        write_json(&dump_path, "sample-pitches.json", &pitches)?;
    }
    dump_stage(
        "global-direct",
        charts,
        receivers,
        receivers.iter().map(|receiver| {
            let sample = scene.direct_sample(receiver, &[], true, taps);
            super::compress_surface(&sample.light, receiver.normal)
        }),
    )?;
    dump_stage(
        "geometric-normals",
        charts,
        receivers,
        charts.iter().flat_map(|(patch, chart)| {
            let normal = super::patch_normal(patch);
            let count = usize::try_from(chart.width.saturating_mul(chart.height)).unwrap_or(0);
            std::iter::repeat_n(
                LightmapTexel {
                    irradiance: normal.map(|value| value.mul_add(0.5, 0.5)),
                    ..LightmapTexel::ZERO
                },
                count,
            )
        }),
    )?;
    dump_stage(
        "shading-normals",
        charts,
        receivers,
        receivers.iter().map(|receiver| LightmapTexel {
            irradiance: receiver.normal.map(|value| value.mul_add(0.5, 0.5)),
            ..LightmapTexel::ZERO
        }),
    )?;
    if let Ok(index) = std::env::var("PLACES_LIGHTING_LOCAL") {
        let light_index = index
            .parse::<usize>()
            .map_err(|error| format!("local-light index: {error}"))?;
        let _emitter = scene
            .emitters
            .get(light_index)
            .ok_or_else(|| "local-light index outside scene".to_string())?;
        dump_stage(
            &format!("local-{light_index}"),
            charts,
            receivers,
            receivers.iter().map(|receiver| {
                let sample = scene.direct_sample(receiver, &[light_index], false, taps);
                super::compress_surface(&sample.light, receiver.normal)
            }),
        )?;
    }
    Ok(())
}

fn requested_rays() -> Result<Vec<RequestedRay>, String> {
    let Some(path) = std::env::var_os("PLACES_LIGHTING_RAYS") else {
        return Ok(Vec::new());
    };
    let metadata = std::fs::metadata(&path).map_err(|error| format!("lighting rays: {error}"))?;
    if !metadata.is_file() || metadata.len() > 1_048_576 {
        return Err("lighting ray input must be a file <= 1 MiB".to_string());
    }
    let file = std::fs::File::open(path).map_err(|error| format!("lighting rays: {error}"))?;
    let rays: Vec<RequestedRay> = serde_json::from_reader(std::io::BufReader::new(file))
        .map_err(|error| format!("lighting ray JSON: {error}"))?;
    if rays.len() > 4096
        || rays.iter().any(|ray| {
            !ray.origin
                .iter()
                .chain(&ray.direction)
                .all(|v| v.is_finite())
                || !(1.0e-10..=1.0e10).contains(&length(ray.direction))
                || ray
                    .max_distance
                    .is_some_and(|limit| !limit.is_finite() || !(0.0..=1.0e6).contains(&limit))
        })
    {
        return Err(
            "lighting rays must be <=4096 finite, nonzero vectors with finite nonnegative limits"
                .to_string(),
        );
    }
    Ok(rays)
}

#[derive(Serialize)]
struct ChartRecord {
    index: usize,
    offset: usize,
    texel_count: usize,
    page: u16,
    rectangle: [u32; 4],
    kind: &'static str,
    room: Option<usize>,
    origin: [f32; 3],
    u_axis: [f32; 3],
    v_axis: [f32; 3],
    diagonal_correction: [f32; 3],
    triangle: bool,
    geometric_normal: [f32; 3],
    texels_per_metre: [f32; 2],
}

fn chart_record(index: usize, offset: usize, patch: &LightmapPatch, chart: &Chart) -> ChartRecord {
    let (width, height) = patch.extent_m();
    ChartRecord {
        index,
        offset,
        texel_count: usize::try_from(chart.width.saturating_mul(chart.height)).unwrap_or(0),
        page: chart.page,
        rectangle: [chart.x, chart.y, chart.width, chart.height],
        kind: patch.kind.name(),
        room: patch.room,
        origin: patch.origin,
        u_axis: patch.u_axis,
        v_axis: patch.v_axis,
        diagonal_correction: patch.diagonal_correction,
        triangle: patch.is_triangular(),
        geometric_normal: super::patch_normal(patch),
        texels_per_metre: [
            f32::from(u16::try_from(chart.width.saturating_sub(1)).unwrap_or(u16::MAX))
                / width.max(1.0e-10),
            f32::from(u16::try_from(chart.height.saturating_sub(1)).unwrap_or(u16::MAX))
                / height.max(1.0e-10),
        ],
    }
}

/// Validate the shipped diagnostic page envelope before allocating images.
fn chart_within_dump_bounds(chart: &Chart) -> bool {
    chart.width > 0
        && chart.height > 0
        && usize::from(chart.page) < LIGHTMAP_ATLAS_MAX_PAGES
        && chart
            .x
            .checked_add(chart.width)
            .is_some_and(|end| end <= 1024)
        && chart
            .y
            .checked_add(chart.height)
            .is_some_and(|end| end <= 1024)
}

/// Dumps an isolated stage as tone-mapped receiver lighting atlas PNGs and
/// linear RGB f32 little-endian data in chart/row/column order. Metadata maps
/// every sample back to its chart, world position and geometric normal.
pub(super) fn dump_stage(
    stage: &str,
    charts: &[(LightmapPatch, Chart)],
    receivers: &[TransportReceiver],
    values: impl Iterator<Item = LightmapTexel>,
) -> Result<(), String> {
    let Some(dump_path) = directory(DUMP_ENV) else {
        return Ok(());
    };
    let semantics = stage_semantics(stage)?;
    if charts
        .iter()
        .any(|(_, chart)| !chart_within_dump_bounds(chart))
    {
        return Err("lighting dump chart outside the validated atlas bounds".to_string());
    }
    let records = chart_records(charts)?;
    let expected = records
        .last()
        .map_or(0, |record| record.offset.saturating_add(record.texel_count));
    let linear = reconstruct_samples(receivers, values, expected)?;
    std::fs::create_dir_all(&dump_path)
        .map_err(|error| format!("lighting dump directory: {error}"))?;
    if !dump_path.join("charts.json").exists() {
        dump_receivers(&dump_path, receivers)?;
        write_json(&dump_path, "charts.json", &records)?;
    }
    let path = dump_path.join(format!("{stage}.rgb-f32le"));
    let mut file = BufWriter::new(create_file(&path)?);
    for value in &linear {
        for channel in value {
            file.write_all(&channel.to_le_bytes())
                .map_err(|error| format!("lighting dump: {error}"))?;
        }
    }
    file.flush()
        .map_err(|error| format!("lighting dump: {error}"))?;
    dump_page_images(&dump_path, stage, charts, &linear)?;
    write_json(
        &dump_path,
        &format!("{stage}.json"),
        &serde_json::json!({
            "format_version": 1_u32,
            "origin": "live-transport-solve",
            "stage": stage,
            "semantics": semantics,
            "channel": if stage.ends_with("normals") { "encoded-normal-rgb" } else { "receiver-reconstructed-linear-rgb" },
            "samples": expected,
            "order": "chart index, row, column; chart offsets are sample offsets",
            "data": format!("{stage}.rgb-f32le"),
            "encoding": "3 x IEEE754 f32 little-endian per sample",
            "normal": "actual transport receiver shading normal",
            "png_mapping": "transport soft_clip, then round clamped display channels to RGBA8; no additional gamma transform; chart interiors only, no dilated gutters",
            "coefficient_subtraction": "reconstructed RGB differences are image comparisons; nonlinear light_at is not additive",
            "switchable_lights": if stage.starts_with("local-") { "explicit selected emitter; may include a switchable source" } else { "physical stages describe the base solve, excluding switchable sources; normal stages have no light sources" }
        }),
    )
}

fn dump_page_images(
    dump_path: &Path,
    stage: &str,
    charts: &[(LightmapPatch, Chart)],
    linear: &[[f32; 3]],
) -> Result<(), String> {
    let pages = charts
        .iter()
        .map(|(_, chart)| chart.page)
        .max()
        .unwrap_or(0);
    let edge = charts
        .iter()
        .map(|(_, chart)| {
            chart
                .x
                .saturating_add(chart.width)
                .max(chart.y.saturating_add(chart.height))
        })
        .max()
        .unwrap_or(1)
        .next_power_of_two()
        .min(1024);
    for page_index in 0..=pages {
        let mut page =
            LightmapPage::empty(edge).map_err(|error| format!("lighting dump: {error:?}"))?;
        let mut offset = 0_usize;
        for (_, chart) in charts {
            for row in 0..chart.height {
                for column in 0..chart.width {
                    if chart.page == page_index
                        && let Some(rgb) = linear.get(offset)
                    {
                        page.set_texel(
                            chart.x.saturating_add(column),
                            chart.y.saturating_add(row),
                            LightmapTexel {
                                irradiance: *rgb,
                                direction: [0.0; 3],
                                ..LightmapTexel::ZERO
                            },
                        );
                    }
                    offset = offset.saturating_add(1);
                }
            }
        }
        write_bytes(
            dump_path,
            &format!("{stage}-page{page_index}.png"),
            &page_png_bytes(&page)?,
        )?;
    }
    Ok(())
}

pub(crate) fn write_json(
    directory: &Path,
    name: &str,
    value: &impl Serialize,
) -> Result<(), String> {
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("lighting dump directory: {error}"))?;
    let path = directory.join(name);
    if path.exists() {
        return Err(format!("lighting dump refuses existing {}", path.display()));
    }
    let temporary = directory.join(format!(".{name}.{}.tmp", std::process::id()));
    let file = create_file(&temporary)?;
    let result = (|| {
        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, value)
            .map_err(|error| format!("lighting dump JSON: {error}"))?;
        writer
            .flush()
            .map_err(|error| format!("lighting dump flush: {error}"))?;
        // Linking a fully flushed temporary publishes atomically and fails if
        // another writer has already created the final name.
        std::fs::hard_link(&temporary, &path)
            .map_err(|error| format!("lighting dump publish: {error}"))
    })();
    let cleanup =
        std::fs::remove_file(&temporary).map_err(|error| format!("lighting dump cleanup: {error}"));
    result.and(cleanup)
}

pub(crate) fn create_file(path: &Path) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("diagnostic output {}: {error}", path.display()))
}

pub(crate) fn write_bytes(directory: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let mut file = create_file(&directory.join(name))?;
    file.write_all(bytes)
        .map_err(|error| format!("diagnostic output: {error}"))
}

/// Writes the same chart identity/mapping schema for live and saved data.
pub(crate) fn write_charts(
    directory: &Path,
    charts: &[(LightmapPatch, Chart)],
) -> Result<(), String> {
    write_json(directory, "charts.json", &chart_records(charts)?)
}

fn chart_records(charts: &[(LightmapPatch, Chart)]) -> Result<Vec<ChartRecord>, String> {
    let mut offset = 0_usize;
    charts
        .iter()
        .enumerate()
        .map(|(index, (patch, chart))| {
            let record = chart_record(index, offset, patch, chart);
            offset = offset
                .checked_add(record.texel_count)
                .filter(|count| {
                    *count
                        <= LIGHTMAP_ATLAS_MAX_PAGES
                            .saturating_mul(1024)
                            .saturating_mul(1024)
                })
                .ok_or_else(|| "lighting dump receiver count exceeds atlas budget".to_string())?;
            Ok(record)
        })
        .collect()
}

fn reconstruct_samples(
    receivers: &[TransportReceiver],
    values: impl Iterator<Item = LightmapTexel>,
    expected: usize,
) -> Result<Vec<[f32; 3]>, String> {
    if receivers.len() != expected {
        return Err("lighting dump receiver count does not match charts".to_string());
    }
    let mut source = values;
    let linear = receivers
        .iter()
        .map(|receiver| {
            source
                .next()
                .map(|value| value.light_at(receiver.normal))
                .ok_or_else(|| "lighting dump has fewer values than receivers".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if source.next().is_some() {
        return Err("lighting dump has more values than receivers".to_string());
    }
    Ok(linear)
}

fn dump_receivers(directory: &Path, receivers: &[TransportReceiver]) -> Result<(), String> {
    let mut floating = BufWriter::new(create_file(&directory.join("receivers.f32le"))?);
    let mut surfaces = BufWriter::new(create_file(&directory.join("receiver-surfaces.u32le"))?);
    for receiver in receivers {
        for channel in receiver
            .position
            .iter()
            .chain(&receiver.ray_origin)
            .chain(&receiver.normal)
            .chain(&receiver.albedo)
            .chain(&receiver.attenuation)
            .chain(std::iter::once(&receiver.area))
        {
            floating
                .write_all(&channel.to_le_bytes())
                .map_err(|error| format!("receiver dump: {error}"))?;
        }
        surfaces
            .write_all(&receiver.surface.to_le_bytes())
            .map_err(|error| format!("receiver dump: {error}"))?;
    }
    floating
        .flush()
        .map_err(|error| format!("receiver dump: {error}"))?;
    surfaces
        .flush()
        .map_err(|error| format!("receiver dump: {error}"))?;
    write_json(
        directory,
        "receivers.json",
        &serde_json::json!({
            "format_version": 1_u32, "samples": receivers.len(),
            "data": "receivers.f32le", "stride_f32": 16_u32,
            "fields": ["position.xyz", "ray_origin.xyz", "normal.xyz", "albedo.rgb", "attenuation.rgb", "area_m2"],
            "surfaces": "receiver-surfaces.u32le", "missing_surface": u32::MAX,
            "order": "charts.json offset + row * chart width + column",
            "surface_identity": "transport triangle index; caster-ranges.json names scene owners; u32::MAX means no nearby surface",
            "position_contract": "surface-offset sample position; ray_origin additionally inset from chart boundary"
        }),
    )
}

fn stage_semantics(stage: &str) -> Result<&'static str, String> {
    match stage {
        "direct" => Ok(
            "integrated physical direct lighting, with receiver-footprint edge refinement; local nonswitchable and global sources",
        ),
        "bounced" => Ok(
            "physical direct plus all solved diffuse bounce orders before indirect filtering and authored fill",
        ),
        "indirect" => {
            Ok("all solved diffuse bounce orders only, before indirect filtering and authored fill")
        }
        "filtered" => Ok("denoised indirect plus unchanged physical direct, before authored fill"),
        "filled" => Ok(
            "filtered combined lighting plus visibility-supported authored recovery fill for eligible receiver classes",
        ),
        "global-direct" => Ok(
            "global physical direct recomputed at the receiver ray origin; point samples, not the integrated direct-pass decomposition",
        ),
        "geometric-normals" => {
            Ok("chart geometric normals encoded as 0.5 * normal + 0.5; no lighting")
        }
        "shading-normals" => {
            Ok("actual receiver shading normals encoded as 0.5 * normal + 0.5; no lighting")
        }
        local
            if local.strip_prefix("local-").is_some_and(|index| {
                !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
            }) =>
        {
            Ok(
                "one local emitter recomputed at receiver point samples; not the integrated direct-pass decomposition",
            )
        }
        _ => Err("unknown or unsafe lighting diagnostic stage name".to_string()),
    }
}

/// Bounded geometry-only ray experiment. MASK/BLEND and water faces are
/// excluded explicitly; their transport contract still requires the CPU path.
pub(super) fn dump_gpu_probe(
    scene: &TransportScene,
    charts: &[(LightmapPatch, Chart)],
) -> Result<(), String> {
    if !cpu_audits_allowed() {
        return Ok(());
    }
    let Some(path) = std::env::var_os(GPU_PROBE_ENV) else {
        return Ok(());
    };
    let triangles: Vec<_> = scene
        .triangles
        .iter()
        .enumerate()
        .filter_map(|(index, triangle)| {
            let alpha = scene.surface_alpha.get(index).and_then(Option::as_ref);
            (!triangle.transmissive
                && alpha.as_ref().is_none_or(|surface| {
                    surface.alpha.mode == crate::engine::materials::AlphaMode::Opaque
                }))
            .then_some(*triangle)
        })
        .collect();
    let excluded = scene.triangles.len().saturating_sub(triangles.len());
    if triangles.is_empty() || triangles.len() > gpu_oracle::MAX_TRIANGLES {
        return Err("GPU probe geometry exceeds bounded experiment".into());
    }
    let probe = TransportScene::new(triangles, Vec::new()).ok_or("invalid probe geometry")?;
    let receivers = scene
        .receivers(charts, None)
        .map_err(|error| error.name().to_string())?;
    let count = receivers.len().min(16_384);
    let rays: Vec<_> = (0..count)
        .filter_map(|index| {
            let receiver = receivers.get(
                index
                    .saturating_mul(receivers.len())
                    .checked_div(count.max(1))?,
            )?;
            let local = super::hemisphere_sequence(1, u8::try_from(index % 3).ok()?)
                .first()
                .copied()?;
            let (direction, limit) = if index.is_multiple_of(2) && !scene.emitters.is_empty() {
                let light = scene
                    .emitters
                    .get(index.checked_rem(scene.emitters.len())?)?;
                let delta = super::sub(light.position, receiver.ray_origin);
                let distance = length(delta);
                if distance <= 0.0 {
                    return None;
                }
                (scale(delta, 1.0 / distance), distance)
            } else {
                (super::hemisphere_sample(receiver.normal, local), 100_000.0)
            };
            Some((receiver.ray_origin, direction, limit))
        })
        .collect();
    let started = std::time::Instant::now();
    let expected = super::parallel_map(rays.len(), 12, None, |index| {
        rays.get(index).map_or(0, |(origin, direction, limit)| {
            u32::from(probe.any_hit(*origin, *direction, *limit))
        })
    })
    .map_err(|error| error.name().to_string())?;
    let cpu_ms = started.elapsed().as_secs_f64() * 1_000.0_f64;
    let snapshot = gpu_oracle::capture(&probe, rays, expected, cpu_ms, excluded);
    write_json(&PathBuf::from(path), "snapshot.json", &snapshot)?;
    crate::engine::logging::info("[solver-probe] bounded real-scene snapshot complete");
    Ok(())
}
