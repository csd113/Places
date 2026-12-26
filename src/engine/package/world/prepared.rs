//! Decode a single prepared world with identical bounds for Play and inspection.
//! Inspection releases each large record before opening the next.

use std::io::{Read, Seek};

use crate::engine::package::{
    self, MAX_BINARY_BYTES, MAX_COLLISION_BYTES, MAX_NAVIGATION_BYTES, Manifest, PackageReader,
    collision::CompiledCollision, navigation::NavGrid,
};
use crate::engine::perf::loading::StageTimer;
use crate::engine::progress::check_cancelled;
use crate::engine::render::{LevelMesh, PropMeshBatch};
use crate::engine::resources;

pub fn inspect<R: Read + Seek>(
    archive: &mut PackageReader<R>,
    manifest: &Manifest,
) -> Result<(), String> {
    let mut reader = Reader::new(archive, manifest, "inspect-world")?;
    drop(reader.mesh()?);
    drop(reader.props()?);
    drop(reader.collision()?);
    drop(reader.navigation()?);
    check_cancelled()
}

pub(super) struct Reader<'a, R: Read + Seek> {
    archive: &'a mut PackageReader<R>,
    manifest: &'a Manifest,
    pub(super) timer: StageTimer,
    _admission: resources::DecodeScope,
}

impl<'a, R: Read + Seek> Reader<'a, R> {
    pub(super) fn new(
        archive: &'a mut PackageReader<R>,
        manifest: &'a Manifest,
        scope: &'static str,
    ) -> Result<Self, String> {
        let admission = resources::admission_scope();
        check_cancelled()?;
        Ok(Self {
            archive,
            manifest,
            timer: StageTimer::new(scope),
            _admission: admission,
        })
    }

    pub(super) fn mesh(&mut self) -> Result<LevelMesh, String> {
        let mesh_entry = &self.manifest.world.mesh;
        check_cancelled()?;
        let mesh_bytes = self.archive.read_blob(mesh_entry, MAX_BINARY_BYTES)?;
        self.timer.step("mesh-read");
        check_cancelled()?;
        let mesh = resources::decode(&mesh_bytes, package::mesh::read_mesh)?;
        drop(mesh_bytes);
        self.timer.step("mesh-parse");
        Ok(mesh)
    }

    pub(super) fn props(&mut self) -> Result<Vec<PropMeshBatch>, String> {
        let props_entry = &self.manifest.world.props;
        check_cancelled()?;
        let props_bytes = package::shared_props::read_record(self.archive, props_entry)?;
        self.timer.step("props-read-reconstruct");
        check_cancelled()?;
        let props = resources::decode(&props_bytes, package::props::read_props_compact)?;
        self.timer.step("props-parse");
        super::trace_prop_parse(&props, props_bytes.capacity());
        drop(props_bytes);
        check_cancelled()?;
        Ok(props)
    }

    pub(super) fn collision(&mut self) -> Result<CompiledCollision, String> {
        check_cancelled()?;
        let bytes = self
            .archive
            .read_blob(&self.manifest.world.collision, MAX_COLLISION_BYTES)?;
        resources::decode(&bytes, package::collision::read_collision)
    }

    pub(super) fn navigation(&mut self) -> Result<NavGrid, String> {
        check_cancelled()?;
        let bytes = self
            .archive
            .read_blob(&self.manifest.world.navigation, MAX_NAVIGATION_BYTES)?;
        package::navigation::read_navigation(&bytes)
    }
}

#[cfg(test)]
#[path = "../../tests/prepared_world.rs"]
mod tests;
