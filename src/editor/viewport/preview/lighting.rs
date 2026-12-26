//! Fast preview updates are limited to changes with no mesh, asset, picking,
//! environment or dynamic-object consequences. Compare against the last
//! published scene, never a worker result that may have been superseded.

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::super::EditorPreview;
use crate::engine::level::LevelDef;

#[derive(Clone, Copy)]
pub(in crate::editor::viewport) struct Stamp {
    environment: bool,
    kind: EditorPreview,
    full: [u8; 32],
    world: [u8; 32],
}

impl Stamp {
    pub(super) fn new(
        level: &LevelDef,
        environment: bool,
        kind: EditorPreview,
    ) -> Result<Self, String> {
        let mut world = serde_json::to_value(level).map_err(|error| error.to_string())?;
        let full = fingerprint(&world)?;
        strip_photometry(&mut world);
        Ok(Self {
            environment,
            kind,
            full,
            world: fingerprint(&world)?,
        })
    }

    pub(super) fn can_relight(self, installed: Self) -> bool {
        // Applying the last rendered draft can keep its exact mesh and picks.
        // An explicit reload of a saved document still rechecks asset files.
        let applying =
            installed.kind == EditorPreview::Draft && self.kind == EditorPreview::Document;
        self.environment == installed.environment
            && self.world == installed.world
            && (self.full != installed.full || applying)
    }
}

fn fingerprint(value: &Value) -> Result<[u8; 32], String> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    Ok(Sha256::digest(bytes).into())
}

pub(super) fn strip_photometry(world: &mut Value) {
    if let Some(array) = world
        .get_mut("ceiling_lights")
        .and_then(Value::as_array_mut)
    {
        for fields in array.iter_mut().filter_map(Value::as_object_mut) {
            for name in [
                "brightness",
                "color",
                "range",
                "emission",
                "enabled",
                "falloff",
                "ultraviolet",
                "caustics",
                "switchable",
                "switch_group",
            ] {
                drop(fields.remove(name));
            }
        }
    }
    if let Some(props) = world.get_mut("props").and_then(Value::as_array_mut) {
        for lights in props.iter_mut().filter_map(|prop| prop.get_mut("lights")) {
            // An attached lamp has no independent mesh. Retain the count
            // for per-owner draw routing, source order and buffer capacity.
            if let Some(bulbs) = lights.as_array() {
                *lights = Value::from(bulbs.len());
            }
        }
    }
}
