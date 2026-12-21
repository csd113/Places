//! CPU admission for a prepared variant. Tools consume the primary mesh before
//! opening the props record and keep only model names for a second lighting state.
//! Play keeps the same decoded values and attaches runtime resources separately.

use std::collections::BTreeSet;
use std::io::{Read, Seek};

use crate::engine::lighting::{LevelLighting, lightmap::LevelLightmaps, probes::ProbeField};
use crate::engine::package::{
    self, MAX_BINARY_BYTES, MAX_COLLISION_BYTES, MAX_ENTRY_BYTES, MAX_LIGHTING_BYTES,
    MAX_LIGHTMAP_ATLAS_BYTES, MAX_LIGHTMAP_METADATA_BYTES, MAX_NAVIGATION_BYTES, Manifest,
    PackageReader, Variant, collision::CompiledCollision, navigation::NavGrid,
};
use crate::engine::perf::loading::StageTimer;
use crate::engine::progress::check_cancelled;
use crate::engine::render::{LevelMesh, PropMeshBatch, Vertex};
use crate::engine::resources;

/// Structural inspection also accepts an explicitly failed bake. Currentness,
/// reuse and Play apply the additional playable-lighting policy before decoding.
pub fn inspect<R: Read + Seek>(
    archive: &mut PackageReader<R>,
    manifest: &Manifest,
    variant: &Variant,
) -> Result<(), String> {
    inspect_with(archive, manifest, variant, |_| (), |_, _| ()).map(drop)
}

/// Compute routing and coverage while the records are alive. The compiler
/// decides which authored expectations to compare against that projection.
pub fn inspect_with<R: Read + Seek, T>(
    archive: &mut PackageReader<R>,
    manifest: &Manifest,
    variant: &Variant,
    mesh: impl FnOnce(&LevelMesh) -> T,
    coverage: impl FnOnce(&ProbeField, usize),
) -> Result<(T, Vec<super::ProbePositions>), String> {
    let mut reader = Reader::new(archive, manifest, variant, "inspect-variant")?;
    let (projection, props) = reader.primary(|value| mesh(&value))?;
    let models = if variant.entries.static_light_off.is_some() {
        props
            .into_iter()
            .map(|batch| batch.model)
            .collect::<BTreeSet<_>>()
    } else {
        drop(props);
        BTreeSet::new()
    };
    let lighting = reader.lighting()?;
    if let Some(state) = &variant.entries.static_light_off {
        drop(reader.alternate(state, &lighting, drop, |batch| {
            models.contains(&batch.model)
        })?);
    }
    drop(models);
    drop(reader.collision()?);
    drop(reader.navigation()?);
    drop(reader.lightmaps()?);
    if let Some(field) = reader.irradiance(&lighting)? {
        coverage(&field, lighting.rooms().len());
    }
    drop(lighting);
    let mut positions = Vec::with_capacity(variant.entries.probes.len());
    for payload in &variant.entries.probes {
        positions.push(super::read_probe_positions(
            reader.archive,
            manifest,
            payload,
        )?);
        for name in &payload.cubemaps {
            drop(super::read_cubemap(reader.archive, name, payload)?);
        }
    }
    check_cancelled()?;
    Ok((projection, positions))
}

pub(super) struct Reader<'a, R: Read + Seek> {
    pub(super) archive: &'a mut PackageReader<R>,
    manifest: &'a Manifest,
    variant: &'a Variant,
    pub(super) timer: StageTimer,
    _admission: resources::DecodeScope,
}

impl<'a, R: Read + Seek> Reader<'a, R> {
    pub(super) fn new(
        archive: &'a mut PackageReader<R>,
        manifest: &'a Manifest,
        variant: &'a Variant,
        scope: &'static str,
    ) -> Result<Self, String> {
        let admission = resources::admission_scope();
        check_cancelled()?;
        if variant.lightmap_failure.as_deref() == Some(package::NO_LIGHTMAP_CHARTS) {
            super::validate_playable_lighting(variant)?;
        }
        Ok(Self {
            archive,
            manifest,
            variant,
            timer: StageTimer::new(scope),
            _admission: admission,
        })
    }

    pub(super) fn primary<T>(
        &mut self,
        consume: impl FnOnce(LevelMesh) -> T,
    ) -> Result<(T, Vec<PropMeshBatch>), String> {
        let entries = &self.variant.entries;
        self.geometry(&entries.mesh, &entries.props, consume)
    }

    pub(super) fn alternate<T>(
        &mut self,
        state: &package::manifest::StaticLightEntries,
        lighting: &LevelLighting,
        consume: impl FnOnce(LevelMesh) -> T,
        mut match_model: impl FnMut(&mut PropMeshBatch) -> bool,
    ) -> Result<(T, Vec<PropMeshBatch>), String> {
        if state
            .fixtures
            .iter()
            .any(|index| lighting.fixture_light_index(*index).is_none())
        {
            return Err("static light state references a missing fixture".into());
        }
        let (mesh, mut props) = self.geometry(&state.mesh, &state.props, consume)?;
        for batch in &mut props {
            check_cancelled()?;
            if !match_model(batch) {
                return Err("static light state references an unexpected model".into());
            }
        }
        Ok((mesh, props))
    }

    fn geometry<T>(
        &mut self,
        mesh_entry: &str,
        props_entry: &str,
        consume: impl FnOnce(LevelMesh) -> T,
    ) -> Result<(T, Vec<PropMeshBatch>), String> {
        const CONTRADICTION: &str = "chartless lighting has geometry that references an atlas";
        let chartless =
            self.variant.lightmap_failure.as_deref() == Some(package::NO_LIGHTMAP_CHARTS);
        check_cancelled()?;
        let mesh_bytes = self.archive.read_blob(mesh_entry, MAX_BINARY_BYTES)?;
        self.timer.step("mesh-read");
        check_cancelled()?;
        let mesh = resources::decode(&mesh_bytes, package::mesh::read_mesh)?;
        drop(mesh_bytes);
        self.timer.step("mesh-parse");
        if chartless
            && mesh
                .ranges
                .iter()
                .flat_map(|range| &range.vertices)
                .any(Vertex::is_lightmapped)
        {
            return Err(CONTRADICTION.into());
        }
        let projection = consume(mesh);
        check_cancelled()?;
        let props_bytes = package::shared_props::read_record(self.archive, props_entry)?;
        self.timer.step("props-read-reconstruct");
        check_cancelled()?;
        let props = resources::decode(&props_bytes, package::props::read_props_compact)?;
        self.timer.step("props-parse");
        super::trace_prop_parse(&props, props_bytes.capacity());
        drop(props_bytes);
        check_cancelled()?;
        if chartless
            && props
                .iter()
                .flat_map(|batch| batch.vertices.iter())
                .any(|vertex| vertex.is_lightmapped())
        {
            return Err(CONTRADICTION.into());
        }
        Ok((projection, props))
    }

    pub(super) fn lighting(&mut self) -> Result<LevelLighting, String> {
        check_cancelled()?;
        let bytes = self
            .archive
            .read_blob(&self.variant.entries.lighting, MAX_LIGHTING_BYTES)?;
        package::lighting::read_lighting(&bytes)
    }

    pub(super) fn collision(&mut self) -> Result<CompiledCollision, String> {
        check_cancelled()?;
        let bytes = self
            .archive
            .read_blob(&self.variant.entries.collision, MAX_COLLISION_BYTES)?;
        resources::decode(&bytes, package::collision::read_collision)
    }

    pub(super) fn navigation(&mut self) -> Result<NavGrid, String> {
        check_cancelled()?;
        let bytes = self
            .archive
            .read_blob(&self.variant.entries.navigation, MAX_NAVIGATION_BYTES)?;
        package::navigation::read_navigation(&bytes)
    }

    pub(super) fn lightmaps(&mut self) -> Result<Option<LevelLightmaps>, String> {
        check_cancelled()?;
        let entries = &self.variant.entries;
        match (&entries.lightmaps, &entries.lightmaps_meta) {
            (Some(pages), Some(meta)) => {
                let bytes = self.archive.read_blob(pages, MAX_LIGHTMAP_ATLAS_BYTES)?;
                let metadata = super::read_named_entry(
                    self.archive,
                    self.manifest,
                    meta,
                    MAX_LIGHTMAP_METADATA_BYTES,
                )?;
                package::lightmaps::read_lightmaps_owned(&metadata, bytes).map(Some)
            }
            (None, None) => Ok(None),
            _ => Err("incomplete prepared lightmap pair".into()),
        }
    }

    pub(super) fn irradiance(
        &mut self,
        lighting: &LevelLighting,
    ) -> Result<Option<ProbeField>, String> {
        check_cancelled()?;
        let Some(name) = &self.variant.entries.irradiance else {
            return Ok(None);
        };
        let bytes = self.archive.read_blob(name, MAX_ENTRY_BYTES)?;
        let field = ProbeField::read(&bytes)?;
        super::validate_probe_references(&field, lighting.rooms().len(), lighting.lights().len())?;
        Ok(Some(field))
    }
}
