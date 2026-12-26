//! Opt-in views of data the existing native renderer actually consumes.
//!
//! The camera's padding word selects a diagnostic view of the current
//! geometry and materials. The final view uses the production fragment body.

use std::borrow::Cow;

/// Explicit asset-isolation control; leaves authored state and lighting intact.
pub(super) fn model_hidden(model: &str) -> bool {
    #[cfg(feature = "visual-diagnostics")]
    {
        static MODELS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let models = MODELS.get_or_init(|| {
            if !std::env::var("PLACES_BENCH").is_ok_and(|value| value == "1") {
                return Vec::new();
            }
            let selected: Vec<_> = std::env::var("PLACES_BENCH_HIDE_MODELS")
                .unwrap_or_default()
                .split(';')
                .map(str::trim)
                .filter(|entry| !entry.is_empty() && entry.len() <= 512)
                .take(64)
                .map(str::to_owned)
                .collect();
            if !selected.is_empty() {
                crate::engine::logging::info(format!("[bench] hidden model draws: {selected:?}; authored state/physics/lighting unchanged"));
            }
            selected
        });
        models.iter().any(|selected| {
            selected
                .strip_suffix('*')
                .map_or_else(|| selected == model, |prefix| model.starts_with(prefix))
        })
    }
    #[cfg(not(feature = "visual-diagnostics"))]
    {
        let _model = model;
        false
    }
}

/// Native world diagnostic selected independently of graphics settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VisualDiagnosticMode {
    #[default]
    Final,
    Albedo,
    VertexNormal,
    WorldNormal,
    Direct,
    Indirect,
    Visibility,
    Roughness,
    Depth,
    Distance,
    Validity,
    Age,
    Failures,
    Specular,
    Emission,
    Ultraviolet,
    Caustics,
    Contact,
    ScreenReflections,
    Reflections,
    Clusters,
}

impl VisualDiagnosticMode {
    /// F8 and the named native capture selector use the same ordered list.
    pub const ALL: [Self; 21] = [
        Self::Final,
        Self::Albedo,
        Self::VertexNormal,
        Self::WorldNormal,
        Self::Direct,
        Self::Indirect,
        Self::Visibility,
        Self::Roughness,
        Self::Depth,
        Self::Distance,
        Self::Validity,
        Self::Age,
        Self::Failures,
        Self::Specular,
        Self::Emission,
        Self::Ultraviolet,
        Self::Caustics,
        Self::Contact,
        Self::ScreenReflections,
        Self::Reflections,
        Self::Clusters,
    ];

    /// Parses a supported view, reporting unavailable data separately from typos.
    ///
    /// # Errors
    /// Returns the unavailable-data reason or the list of supported names.
    pub fn parse(selector: &str) -> Result<Self, String> {
        let name = selector.trim().to_ascii_lowercase();
        if let Some(reason) = Self::unsupported_reason(&name) {
            return Err(format!(
                "visual diagnostic `{name}` is unavailable: {reason}"
            ));
        }
        Self::ALL
            .into_iter()
            .find(|mode| mode.name() == name)
            .ok_or_else(|| {
                let names = Self::ALL.map(Self::name).join(", ");
                format!("unknown visual diagnostic `{name}`; supported: {names}")
            })
    }

    /// Data absent from the resident GPU payload must not get a substitute view.
    #[must_use]
    pub fn unsupported_reason(name: &str) -> Option<&'static str> {
        match name {
            "metallic" => Some("the renderer has no metallic shader input"),
            _ => None,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Final => "final",
            Self::Albedo => "albedo",
            Self::VertexNormal => "vertex-normal",
            Self::WorldNormal => "world-normal",
            Self::Direct => "direct",
            Self::Indirect => "indirect",
            Self::Visibility => "visibility",
            Self::Roughness => "roughness",
            Self::Depth => "depth",
            Self::Distance => "distance",
            Self::Validity => "validity",
            Self::Age => "age",
            Self::Failures => "failures",
            Self::Specular => "specular",
            Self::Emission => "emission",
            Self::Ultraviolet => "ultraviolet",
            Self::Caustics => "caustics",
            Self::Contact => "contact",
            Self::ScreenReflections => "ssr",
            Self::Reflections => "reflections",
            Self::Clusters => "clusters",
        }
    }

    /// Exact small integer carried in camera padding, read by diagnostics.wgsl.
    #[must_use]
    pub const fn code(self) -> u16 {
        match self {
            Self::Final => 0,
            Self::Albedo => 1,
            Self::VertexNormal => 2,
            Self::WorldNormal => 3,
            Self::Direct => 4,
            Self::Indirect => 5,
            Self::Visibility => 6,
            Self::Roughness => 7,
            Self::Depth => 8,
            Self::Distance => 9,
            Self::Validity => 10,
            Self::Age => 11,
            Self::Failures => 12,
            Self::Specular => 13,
            Self::Emission => 14,
            Self::Ultraviolet => 15,
            Self::Caustics => 16,
            Self::Contact => 17,
            Self::ScreenReflections => 18,
            Self::Reflections => 19,
            Self::Clusters => 20,
        }
    }

    /// Request optional per-probe counters or a compositor view. The isolated
    /// direct-only benchmark overrides only normal presentation.
    pub(super) const fn lighting_control(self, direct_only: bool) -> u32 {
        match self {
            Self::Final if direct_only => 1,
            Self::Final => 0,
            Self::Validity => 4,
            Self::Age => 5,
            Self::Failures => 6,
            Self::Contact => 8,
            Self::ScreenReflections => 9,
            Self::Reflections => 10,
            Self::Albedo
            | Self::VertexNormal
            | Self::WorldNormal
            | Self::Direct
            | Self::Indirect
            | Self::Visibility
            | Self::Roughness
            | Self::Depth
            | Self::Distance
            | Self::Specular
            | Self::Emission
            | Self::Ultraviolet
            | Self::Caustics
            | Self::Clusters => 2,
        }
    }

    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Final)
    }

    #[must_use]
    pub fn next(self) -> Self {
        let position = Self::ALL.iter().position(|mode| *mode == self).unwrap_or(0);
        Self::ALL
            .get(position.saturating_add(1))
            .copied()
            .unwrap_or(Self::Final)
    }

    /// Machine-readable capture provenance includes the view's physical meaning.
    #[must_use]
    pub const fn meaning(self) -> &'static str {
        match self {
            Self::Final => "Normal presentation with the selected exposure, atmosphere and bloom.",
            Self::Albedo => "Linear base reflectance including vertex and material tints.",
            Self::VertexNormal => "Interpolated world normal before the material normal map.",
            Self::WorldNormal => "World-space shading normal after normal mapping and sidedness.",
            Self::Direct => "Visible direct diffuse before albedo, compressed with x / (1 + x).",
            Self::Indirect => {
                "Probe irradiance on the current normal, compressed with x / (1 + x)."
            }
            Self::Visibility => "Light visibility weighted by incident attenuation and cosine.",
            Self::Roughness => "Authored roughness from the material binding.",
            Self::Depth => "Projected depth in the camera clip range.",
            Self::Distance => "Camera distance in metres, white at 100 m.",
            Self::Validity => "Invalid, valid and visibility-weighted support in RGB.",
            Self::Age => "Average probe age in frames, green at zero and red at 32.",
            Self::Failures => "Rejected probe samples scaled by 64 in red.",
            Self::Specular => {
                "Direct specular radiance before atmosphere, compressed with x / (1 + x)."
            }
            Self::Emission => "Material emission including masks, switches and animation.",
            Self::Ultraviolet => "Visible fluorescent response to active UV sources.",
            Self::Caustics => "Signed caustic modulation, grey at zero.",
            Self::Contact => "Screen-space ambient visibility, white for unobscured pixels.",
            Self::ScreenReflections => "Confidence in the current screen-space reflection hit.",
            Self::Reflections => {
                "Opaque reflection radiance after screen and local environment blending."
            }
            Self::Clusters => "Potential light count per fragment, dark blue to yellow at 16.",
        }
    }
}

// Keep the actual coverage, tangent, emitter, and probe evaluations. Replace
// only the result of the main camera, never the radiance fed back into a cube.
const SHADE_HOOK: &str = "    if (editor_ceiling_hidden(in)) { discard; }";
const DIAGNOSTIC_HOOK: &str = "
    let visual_mode = u32(max(0.0,camera.view_mode));
    if visual_mode != 0u && (visual_mode < 17u || visual_mode > 19u) {
        let base_color = base_linear * material.albedo_tint.rgb * in.color.rgb;
        out.color = visual_diagnostic_color(in, base_color, normal, direct, indirect,
            emission, fluorescence, focused, visual_mode);
    }";

/// Adds a branch only in feature builds. Mode zero executes the original body.
#[must_use]
pub fn world_shader_source(production: &'static str) -> Cow<'static, str> {
    let replacement = format!("{SHADE_HOOK}{DIAGNOSTIC_HOOK}");
    let mut source = production.replacen(SHADE_HOOK, &replacement, 1);
    source.push_str(include_str!("diagnostics.wgsl"));
    Cow::Owned(source)
}

/// Facts from the capture's actual base-scene encoding, before presentation
/// and emissive duplicates. Vertex totals retain the draw route's definition;
/// they are never converted into an inferred triangle count.
#[must_use]
pub fn capture_submission(totals: &super::world::WorldDrawTotals) -> serde_json::Value {
    serde_json::json!({
        "draw_calls": totals.draw_calls,
        "effective_emission_visible": totals.emissive_visible,
        "frustum_visible_batches": totals.visible_batches,
        "frustum_visible_distinct_vertices": totals.visible_vertices,
        "submitted_indices": totals.visible_indices,
        "submitted_triangles": totals.visible_indices.checked_div(3).unwrap_or_default(),
        "texture_binds": totals.texture_binds,
        "material_binds": totals.material_binds,
        "scope": "base-scene accounted world/props/dynamics/actors plus decals/effects; excludes sky, reflections, emissive duplicates, post and UI",
        "visibility": "CPU frustum acceptance and encoded draws, not GPU occlusion visibility or FPS",
        "vertices": "sum of distinct indexed vertices per submitted range/object, not a globally deduplicated count or triangle estimate",
    })
}
