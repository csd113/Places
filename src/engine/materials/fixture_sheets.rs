//! Catalog and pack artwork for the visible faces of light fixtures.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::{MaterialTable, PackMaterials, RawImage, TextureCache};
use crate::engine::level::LevelDef;

/// One face slot and its decoded artwork. Equal sheets share image data.
#[derive(Clone, Debug)]
pub struct ResolvedFixtureSheet {
    /// Family the sheet draws.
    pub kind: crate::engine::lighting::FixtureKind,
    /// Fixture-face material index this entry fills.
    pub slot: u32,
    /// Session-unique decode/dedupe key: the catalog image path, or the pack's own
    /// `pack:<namespace>:<path>` key.
    pub key: String,
    /// Where the sheet came from; decides its GPU lifetime.
    pub origin: crate::engine::materials::TextureOrigin,
    /// Decoded pixels, shared with the session cache.
    pub image: Arc<RawImage>,
}

/// Each preparation has one asset root, at most one pack, and one fixture-face
/// colour interpretation. Catalog paths double as logical keys. Pack aliases
/// resolve to the supplying entry in that pack's own namespace.
#[derive(PartialEq, Eq, Hash)]
enum SheetSource<'a> {
    Catalog(&'a str),
    Pack(&'a str),
}

#[derive(Default)]
struct FixtureSheets<'a> {
    ordered: Vec<ResolvedFixtureSheet>,
    first: HashMap<SheetSource<'a>, usize>,
}

impl<'a> FixtureSheets<'a> {
    /// Reuse the first successful placement's pixels and content key. A failed
    /// read leaves no entry, so a later placement can retry it.
    fn image(
        &mut self,
        source: SheetSource<'a>,
        load: impl FnOnce() -> Result<(Arc<RawImage>, String), String>,
    ) -> Result<(Arc<RawImage>, String), String> {
        if let Some(&index) = self.first.get(&source)
            && let Some(sheet) = self.ordered.get(index)
        {
            return Ok((Arc::clone(&sheet.image), sheet.key.clone()));
        }
        let image = load()?;
        // The caller appends every successful sheet or aborts the preparation.
        let _previous = self.first.insert(source, self.ordered.len());
        Ok(image)
    }
}

/// Resolves the visible-face sheets of the fixture families a level places.
///
/// Built-in fixtures resolve the image their catalog entry names, exactly like an
/// external decal sheet: the catalog owns the file, this decodes it through the
/// shared session cache and the standard image loader. A `pack:` fixture id uses
/// the pack's own sheet for its family instead, so a level pack can still
/// restyle a built-in fixture without touching the catalog.
///
/// Each slot follows the fixture ordinal. A missing sheet draws the white
/// fallback with the fixture's authored emission; a named sheet that cannot be
/// read or decoded logs the fixture id and falls back in the same way.
///
/// # Errors
/// Returns cancellation or a level texture-budget error before retaining excessive sheets.
pub fn resolve_fixture_sheets(
    level: &LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
    pack: Option<&PackMaterials>,
    cache: &mut TextureCache,
    materials: &MaterialTable,
) -> Result<Vec<ResolvedFixtureSheet>, String> {
    let mut images: HashSet<_> = materials
        .textures()
        .iter()
        .map(|texture| Arc::as_ptr(&texture.image))
        .collect();
    let mut texture_bytes = materials.decoded_texture_bytes();
    let root = crate::engine::assets::resolve_asset_root();
    // Decode the distinct fixture sheets ahead of the serial pass, exactly like
    // a level's own materials: each family's sheet is one independent image, and
    // a level with many fixtures of one family then pays its decode once.
    if let Some(asset_root) = root.as_deref() {
        let references = level
            .ceiling_lights
            .iter()
            .filter_map(|light| catalog.fixture_sheet_path(&light.fixture))
            .map(|path| (path, path));
        cache.prefetch_references(asset_root, references);
    }
    // Prefetch is speculative. Only the serial read below establishes the
    // current image revision for the rest of this preparation.
    let mut sheets = FixtureSheets::default();
    for (fixture_index, light) in level.ceiling_lights.iter().enumerate() {
        crate::engine::resources::checkpoint()?;
        let kind = crate::engine::lighting::fixture_profile(&light.fixture).kind;
        let mut sheet = match resolve_fixture_sheet(
            &light.fixture,
            kind,
            catalog,
            pack,
            root.as_deref(),
            cache,
            &mut sheets,
        ) {
            Ok(Some(sheet)) => sheet,
            Ok(None) => continue,
            Err(error) => {
                crate::engine::logging::warn_once(
                    format!("fixture-sheet:{}:{error}", light.fixture),
                    format!("[fixtures] {error}; drawing the untextured sheet instead"),
                );
                continue;
            }
        };
        if images.insert(Arc::as_ptr(&sheet.image)) {
            texture_bytes = texture_bytes.saturating_add(sheet.image.rgba.len());
            crate::engine::materials::check_texture_bytes(texture_bytes)?;
        }
        sheet.slot = crate::engine::level::fixture_face_material_index(fixture_index);
        sheets.ordered.push(sheet);
    }
    Ok(sheets.ordered)
}

/// One fixture family's sheet: the pack's own artwork for a `pack:` id, else
/// the catalog image the light entry names, else nothing.
///
/// `Ok(None)` is "this fixture has no sheet to draw" (an unknown id, a pack
/// fixture the pack does not carry): a state to degrade from quietly. `Err` is a
/// sheet that exists but cannot be decoded, which is an authoring mistake and is
/// reported.
fn resolve_fixture_sheet<'a>(
    fixture_id: &str,
    kind: crate::engine::lighting::FixtureKind,
    catalog: &'a crate::engine::assets::AssetCatalog,
    pack: Option<&'a PackMaterials>,
    asset_root: Option<&Path>,
    cache: &mut TextureCache,
    sheets: &mut FixtureSheets<'a>,
) -> Result<Option<ResolvedFixtureSheet>, String> {
    if fixture_id.starts_with("pack:") {
        let Some(pack_id) = pack else {
            return Ok(None);
        };
        let Some((path, canonical)) = pack_id.texture_reference(fixture_id) else {
            return Ok(None);
        };
        let (image, key) = sheets
            .image(SheetSource::Pack(canonical), || {
                pack_id.decode_cached(cache, &path)
            })
            .map_err(|error| format!("fixture `{fixture_id}`: {error}"))?;
        return Ok(Some(ResolvedFixtureSheet {
            kind,
            slot: 0,
            key,
            origin: crate::engine::materials::TextureOrigin::Pack,
            image,
        }));
    }

    let Some(path) = catalog.fixture_sheet_path(fixture_id) else {
        return Ok(None);
    };
    let Some(root) = asset_root else {
        return Err(format!(
            "fixture `{fixture_id}` sheet `{path}`: the asset root is missing"
        ));
    };
    let (image, key) = sheets
        .image(SheetSource::Catalog(path), || {
            cache.load_relative(root, path, path)
        })
        .map_err(|error| format!("fixture `{fixture_id}` sheet `{path}`: {error}"))?;
    Ok(Some(ResolvedFixtureSheet {
        kind,
        slot: 0,
        key,
        origin: crate::engine::materials::TextureOrigin::Catalog,
        image,
    }))
}
