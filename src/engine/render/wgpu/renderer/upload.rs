//! Advance staged transfers within the upload window and retire them behind queue fences.

use super::super as gpu;
use super::WgpuRenderer;
use super::budget::charge_model_images;
use super::install::PreparedInstall;
use crate::engine::loader::LoadedLevel;
use crate::engine::logging;
use crate::engine::quality::{TextureClass, TextureQuality};
use gpu::decals::WgpuDecals;
use gpu::material::{WorldMaterialInputs, WorldMaterials};
use gpu::props::PropUpload;
use gpu::readback::poll_upload;
use gpu::texture::TextureCache;
use gpu::world::WorldTextures;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UploadPhase {
    Transport,
    World,
    Textures,
    Materials,
    Auxiliary,
    Props,
    Caustics,
    Decals,
    Dynamic,
    Lighting,
    Commit,
}

enum UploadStep {
    Waiting,
    Advanced,
    Committed,
}

impl WgpuRenderer {
    /// Spend a short CPU slice on ready upload work before presenting again.
    /// Every unit uses the serialized GPU transfer window; pending mip workers
    /// and fences yield immediately, and commit waits for all queued writes.
    pub fn advance_prepared_install(
        &mut self,
        mut before_commit: impl FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        let started = std::time::Instant::now();
        for _ in 0..32_u8 {
            match self.advance_prepared_unit(&mut before_commit)? {
                UploadStep::Waiting => return Ok(false),
                UploadStep::Committed => return Ok(true),
                UploadStep::Advanced => {}
            }
            if started.elapsed() >= std::time::Duration::from_millis(4)
                || self.prepared_install.as_ref().is_some_and(|pending| {
                    (pending.texture_job.is_some() && pending.texture_ready.is_empty())
                        || (pending.phase == UploadPhase::Auxiliary
                            && self.install_pipeline_job.is_some()
                            && pending
                                .auxiliary_sources
                                .as_ref()
                                .is_some_and(std::collections::VecDeque::is_empty)
                            && pending.texture_ready.is_empty()
                            && pending.sky_plan.is_none())
                })
            {
                break;
            }
        }
        Ok(false)
    }

    // Keep the queue fence on the renderer, not on a cancelable request.
    // A new request (including unload-and-retry) must wait for old uploads
    // and draws to release their submitted resources before reusing the window.
    pub(super) fn fence_upload(&mut self) {
        self.track_upload(0);
    }

    fn track_upload(&mut self, strip_bytes: u64) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let _work = crate::engine::perf::workload::span("track_upload", 1);
        let complete = Arc::new(AtomicBool::new(false));
        let completed = Arc::clone(&complete);
        if strip_bytes == 0 && self.queue.submit([]).is_none() {
            self.mark_fatal("Cannot submit the GPU retirement fence".into());
            return;
        }
        self.queue
            .on_submitted_work_done(move || completed.store(true, Ordering::Release));
        self.upload_complete = Some(complete);
        self.pending_strip_bytes = if strip_bytes != 0 {
            self.pending_strip_bytes.saturating_add(strip_bytes)
        } else {
            0
        };
    }

    pub(super) fn upload_window_available(&mut self) -> Result<bool, String> {
        let _work = crate::engine::perf::workload::span("poll_upload", 1);
        if self.upload_complete.is_none() {
            return Ok(true);
        }
        poll_upload(&self.device, wgpu::wgt::PollType::Poll)
            .map_err(|error| format!("Cannot complete prepared uploads: {error}"))?;
        Ok(self.reap_submitted())
    }

    pub(super) fn reap_submitted(&mut self) -> bool {
        if self
            .upload_complete
            .as_ref()
            .is_some_and(|complete| complete.load(std::sync::atomic::Ordering::Acquire))
        {
            self.upload_complete = None;
            self.retiring_frozen_bytes = 0;
            self.retiring_planar_bytes = 0;
            self.retiring_history_bytes = 0;
            self.retiring_dynamic_bytes = 0;
            self.retiring_world_bytes = 0;
            self.retiring_runtime_dynamic_copy = false;
            self.tool_geometry_transfer_bytes = 0;
            self.pending_strip_bytes = 0;
        }
        if self.upload_complete.is_none()
            && let Some(live) = &mut self.live
        {
            live.expire_idle();
        }
        self.upload_complete.is_none()
    }

    fn advance_prepared_unit(
        &mut self,
        before_commit: impl FnOnce() -> Result<(), String>,
    ) -> Result<UploadStep, String> {
        self.check_upload_device()?;
        let Some(mut pending) = self.prepared_install.take() else {
            return Ok(UploadStep::Waiting);
        };
        let available = match self.upload_window_available() {
            Ok(ready) => ready,
            Err(error) => {
                self.mark_fatal(error.clone());
                return Err(error);
            }
        };
        // Polling outstanding submissions can deliver the device-loss callback.
        self.check_upload_device()?;
        let next_is_strip = match pending.phase {
            UploadPhase::Textures | UploadPhase::Auxiliary => {
                !pending.texture_ready.is_empty() || pending.texture_job.is_some()
            }
            UploadPhase::Decals => pending
                .decal_upload
                .as_ref()
                .is_some_and(gpu::decals::DecalUpload::has_prepared_strip),
            UploadPhase::Transport
            | UploadPhase::Props
            | UploadPhase::World
            | UploadPhase::Materials
            | UploadPhase::Caustics
            | UploadPhase::Dynamic
            | UploadPhase::Lighting
            | UploadPhase::Commit => false,
        };
        // A newer callback covers every older submission on this queue. Do
        // not pass a retirement fence, mix non-strip writes, or reclaim any
        // bytes early on supersession. One more padded strip must always fit.
        let room = self.pending_strip_bytes != 0
            && next_is_strip
            && self
                .pending_strip_bytes
                .saturating_add(gpu::texture::PREPARED_COPY_BYTES)
                <= pending.transfer_limit;
        if !available && !room {
            let _wait = crate::engine::perf::workload::span("fence_wait", 1);
            self.prepared_install = Some(pending);
            return Ok(UploadStep::Waiting);
        }
        if matches!(pending.phase, UploadPhase::Commit) {
            if let Err(error) = self
                .verify_prepared_install(&pending)
                .and_then(|()| before_commit())
            {
                self.retire_prepared(&pending);
                return Err(error);
            }
            self.commit_prepared_install(pending)?;
            self.fence_upload();
            return Ok(UploadStep::Committed);
        }
        if let Err(error) = self.upload_ready_unit(&mut pending) {
            self.retire_prepared(&pending);
            return Err(error);
        }
        self.check_upload_device()?;
        self.prepared_install = Some(pending);
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-upload");
        Ok(UploadStep::Advanced)
    }

    pub(super) fn check_upload_device(&mut self) -> Result<(), String> {
        let _lost = self.check_device_lost();
        self.fatal.clone().map_or(Ok(()), Err)
    }

    fn upload_ready_unit(&mut self, pending: &mut PreparedInstall) -> Result<(), String> {
        let mut uploaded = match pending.phase {
            UploadPhase::Transport => false,
            UploadPhase::Textures => {
                !pending.texture_ready.is_empty()
                    || (pending.texture_job.is_none() && pending.texture_sources.is_empty())
            }
            UploadPhase::Auxiliary => !pending.texture_ready.is_empty(),
            UploadPhase::World
            | UploadPhase::Materials
            | UploadPhase::Props
            | UploadPhase::Caustics
            | UploadPhase::Decals
            | UploadPhase::Dynamic
            | UploadPhase::Lighting
            | UploadPhase::Commit => true,
        };
        let upload_started =
            std::env::var_os("PLACES_LOAD_TRACE").map(|_| std::time::Instant::now());
        let phase = pending.phase;
        // The pinned native wgpu implementation pops thread-local scopes
        // immediately. Finish them before presenting or entering another
        // upload unit, including the queue submit for the transfers.
        let upload_errors = uploaded.then(|| {
            (
                self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
                self.device.push_error_scope(wgpu::ErrorFilter::Validation),
            )
        });
        pending.texture_outcome = gpu::texture::CacheOutcome::Reused;
        self.upload_prepared_step(pending);
        if matches!(phase, UploadPhase::World) {
            uploaded = pending.world.is_some()
                || pending
                    .world_upload
                    .as_ref()
                    .is_some_and(gpu::world::WorldUpload::wrote_upload);
        }
        if matches!(phase, UploadPhase::Props) {
            uploaded = pending
                .props
                .as_mut()
                .is_some_and(PropUpload::take_upload_work);
        }
        if matches!(phase, UploadPhase::Decals) {
            uploaded = pending
                .decal_upload
                .as_ref()
                .is_some_and(gpu::decals::DecalUpload::wrote_upload);
        }
        if matches!(phase, UploadPhase::Textures | UploadPhase::Auxiliary) {
            uploaded = matches!(
                pending.texture_outcome,
                gpu::texture::CacheOutcome::Uploaded
            );
        }
        // A final transaction fence covers builder completion and every queued
        // write, including the last slice whose builder has just been consumed.
        uploaded |= matches!(pending.phase, UploadPhase::Dynamic | UploadPhase::Commit);
        if let Some(started) = upload_started {
            logging::info(format!(
                "[loading-upload] phase={phase:?} ms={:.3} wrote={uploaded} staged_before={} limit={}",
                started.elapsed().as_secs_f64() * 1_000.0_f64,
                self.pending_strip_bytes,
                pending.transfer_limit
            ));
        }
        let stripe = pending.textures.take_strip_submission();
        if stripe != 0 || uploaded || pending.upload_error.is_some() {
            self.track_upload(stripe);
            if stripe != 0 {
                let _window = crate::engine::perf::workload::span(
                    "strip_window",
                    usize::try_from(self.pending_strip_bytes).unwrap_or(usize::MAX),
                );
            }
        }
        if let Some((out_of_memory, validation)) = upload_errors {
            let _scope = crate::engine::perf::workload::span("upload_scope", 1);
            let invalid = pollster::block_on(validation.pop());
            let exhausted = pollster::block_on(out_of_memory.pop());
            if let Some(error) = invalid.or(exhausted) {
                return Err(format!(
                    "Cannot upload the prepared map ({phase:?}): {error}"
                ));
            }
        }
        if let Some(error) = pending
            .upload_error
            .take()
            .or_else(|| pending.textures.take_install_error())
        {
            return Err(error);
        }
        Ok(())
    }

    fn upload_prepared_step(&mut self, pending: &mut PreparedInstall) {
        match pending.phase {
            UploadPhase::Transport => {
                if pending.transport.is_none() {
                    pending.upload_error =
                        Some("Could not admit complete world geometry for ray queries".into());
                    return;
                }
                // The immutable GPU program worker can run during world
                // conversion and image staging. Still join before publication.
                if let Err(error) = self.prepare_install_pipelines(pending) {
                    pending.upload_error = Some(error);
                    return;
                }
                match self.plan_prepared_dynamic(pending) {
                    Ok(geometry) => pending.dynamic = Some(geometry),
                    Err(error) => pending.upload_error = Some(error),
                }
                pending.phase = UploadPhase::World;
            }
            UploadPhase::World => self.upload_world_step(pending),
            UploadPhase::Textures => self.upload_texture_step(pending),
            UploadPhase::Materials => {
                let animations =
                    Self::resolve_animations(&pending.loaded.level, &pending.loaded.materials);
                let Some(setup) = pending.setup.as_ref() else {
                    pending.upload_error = Some("Missing prepared reflection routing".into());
                    return;
                };
                if let Some(world) = &pending.world {
                    pending.world_materials = Some(WorldMaterials::resolve(
                        &self.device,
                        &self.queue,
                        &mut pending.textures,
                        &self.material_layout,
                        WorldMaterialInputs {
                            editor_cutaway: self.editor_ui,
                            draws: world.draws(),
                            materials: &pending.materials,
                            table: &pending.loaded.materials,
                            level: pending.graphics.textures,
                            animations: &animations.materials,
                            fixture_animations: &animations.fixtures,
                            routing: &setup.routing,
                        },
                    ));
                }
                pending.props = Some(PropUpload::new(
                    pending.characters.claimed_models(),
                    pending.graphics.textures,
                    &pending.build.batches,
                ));
                pending.phase = UploadPhase::Auxiliary;
            }
            UploadPhase::Auxiliary => self.upload_auxiliary_step(pending),
            UploadPhase::Props => {
                self.upload_prop_step(pending);
            }
            UploadPhase::Caustics => {
                pending.uploaded_caustics = Some(gpu::caustics::Caustics::upload_prepared(
                    &self.device,
                    &self.queue,
                    &mut pending.textures,
                    &pending.loaded.level,
                    pending.graphics.textures,
                    pending.prepared_caustics.take(),
                ));
                pending.phase = UploadPhase::Decals;
            }
            UploadPhase::Decals => self.upload_decal_step(pending),
            UploadPhase::Dynamic => {
                if let Some(dynamic) = pending.dynamic.as_mut() {
                    match dynamic.geometry.advance(&self.device, &self.queue) {
                        Err(error) => pending.upload_error = Some(error.to_string()),
                        Ok(_) if dynamic.geometry.ready() => pending.phase = UploadPhase::Lighting,
                        Ok(_) => {}
                    }
                }
            }
            UploadPhase::Lighting => match self.upload_lighting(pending) {
                Ok(ready) => {
                    pending.ready_lighting = Some(ready);
                    pending.phase = UploadPhase::Commit;
                }
                Err(error) => pending.upload_error = Some(error),
            },
            UploadPhase::Commit => {}
        }
    }

    fn upload_world_step(&self, pending: &mut PreparedInstall) {
        if pending.world_upload.is_none() {
            pending.world_upload = Some(gpu::world::WorldUpload::new(
                &pending.build.mesh,
                &pending.materials,
                self.editor_ui,
                crate::engine::render::cpu::geometry::water::WaterSheets::new(
                    &pending.loaded.level,
                    &pending.build.mesh,
                    &pending.loaded.materials,
                ),
                None,
            ));
            return;
        }
        if pending.world_upload.as_mut().is_some_and(|upload| {
            upload.advance(
                &self.device,
                &self.queue,
                Some((&pending.loaded.level, &pending.loaded.materials)),
            )
        }) {
            pending.world = pending
                .world_upload
                .take()
                .map(gpu::world::WorldUpload::finish);
            pending.phase = UploadPhase::Textures;
        }
    }

    /// Returns false when the caller can request more CPU work. Give an
    /// uploading image priority over polling the next job, so its result
    /// cannot replace unconsumed strips or advance the install phase.
    fn advance_texture_job(&self, pending: &mut PreparedInstall) -> bool {
        if let Some(mut image) = pending.texture_ready.pop_front() {
            if pending.auxiliary_images.contains(image.key()) {
                if let Err(error) = pending
                    .auxiliary_texture_budget
                    .check(&pending.textures, &image)
                {
                    pending.upload_error = Some(error);
                    return true;
                }
                pending.textures.allow_auxiliary(
                    image.key(),
                    image.origin(),
                    image.resident_bytes(),
                );
            }
            match pending
                .textures
                .install_prepared_image(&self.device, &self.queue, &mut image)
            {
                Ok(Some(outcome)) => pending.texture_outcome = outcome,
                Ok(None) => {
                    pending.texture_outcome = gpu::texture::CacheOutcome::Uploaded;
                    pending.texture_ready.push_front(image);
                    return true;
                }
                Err(error) => {
                    pending.upload_error = Some(error);
                    return true;
                }
            }
            return true;
        }
        if let Some(job) = &pending.texture_job {
            match job.poll() {
                Ok(Some(images)) => {
                    // The next batch may fill the other half of the existing
                    // scratch allowance while the render thread drains this one.
                    pending.texture_ready = images.into();
                    pending.texture_job = None;
                    return false;
                }
                Ok(None) => {
                    let _wait = crate::engine::perf::workload::span("mip_pending", 1);
                }
                Err(error) => pending.upload_error = Some(error),
            }
            return true;
        }
        false
    }

    fn upload_texture_step(&self, pending: &mut PreparedInstall) {
        if self.advance_texture_job(pending) {
            return;
        }
        if !pending.texture_sources.is_empty() {
            match gpu::texture::TextureJob::start_batch(
                &mut pending.texture_sources,
                &pending.textures,
                self.device.limits().max_texture_dimension_2d,
            ) {
                Ok(job) => pending.texture_job = job,
                Err(error) => pending.upload_error = Some(error),
            }
            return;
        }
        if !pending.texture_ready.is_empty() {
            return;
        }
        // Resolve every original slot, including repeated fixture faces.
        let _work =
            crate::engine::perf::workload::span("fixture_slots", pending.loaded.light_sheets.len());
        pending.fixture_sheets = Self::fixture_sheets_with_cache(
            &self.device,
            &self.queue,
            &mut pending.textures,
            &pending.loaded,
            pending.graphics.textures,
        );
        if let Some(world) = &pending.world {
            pending.world_textures = Some(WorldTextures::resolve(
                &mut pending.textures,
                &self.device,
                &self.queue,
                world.draws(),
                &pending.materials,
                &pending.loaded.materials,
                &pending.fixture_sheets,
                pending.graphics.textures,
            ));
        }
        pending.phase = UploadPhase::Materials;
    }

    fn upload_prop_step(&self, pending: &mut PreparedInstall) {
        let began = std::time::Instant::now();
        if let Some(props) = pending.props.as_mut() {
            props.begin_step(began);
        }
        while let Some(batch) = pending.build.batches.get(pending.prop_cursor) {
            if let Some(props) = &mut pending.props {
                let result = props.advance_staged_batch(
                    &self.device,
                    &self.queue,
                    &mut pending.textures,
                    &self.material_layout,
                    batch,
                );
                match result {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        pending.upload_error = Some(error);
                        return;
                    }
                }
            }
            pending.prop_cursor = pending.prop_cursor.saturating_add(1);
            if began.elapsed() >= std::time::Duration::from_millis(4) {
                break;
            }
        }
        if pending.prop_cursor >= pending.build.batches.len() {
            pending.phase = UploadPhase::Caustics;
        }
    }

    pub(super) fn bind_decal_caustics(&mut self) {
        for pipeline in [
            &mut self.decal_pipeline,
            &mut self.decal_reflection_pipeline,
            &mut self.decal_scene_pipeline,
        ]
        .into_iter()
        .flatten()
        {
            pipeline.bind_caustics(&self.device, &self.caustics, &self.textures);
        }
    }

    /// Uploads the level's decal batches against the current pipelines.
    pub(super) fn upload_decals(
        &mut self,
        mesh: &crate::engine::render::cpu::mesh::LevelMesh,
        level: &crate::engine::level::LevelDef,
    ) {
        self.bind_decal_caustics();
        let Some(pipeline) = self.decal_pipeline.as_ref() else {
            return;
        };
        let asset_root = crate::engine::assets::resolve_asset_root();
        let decals = WgpuDecals::upload(
            &self.device,
            &self.queue,
            pipeline.sheet_layout(),
            &self.textures,
            gpu::decals::DecalUploadInputs {
                mesh,
                level,
                catalog: self.prop_catalog.assets(),
                asset_root: asset_root.as_deref(),
            },
            self.texture_quality,
        );
        logging::info(format!(
            "[wgpu] decals: {} draw(s), {} chunk(s), {} sheet(s) ({} external, {} diagnostic)",
            decals.stats().draws,
            decals.stats().chunks,
            decals.stats().sheets,
            decals.stats().external_sheets,
            decals.stats().diagnostic_sheets,
        ));
        self.decals = Some(decals);
    }

    /// Sheet slots match fixture ordinals. The texture cache shares the image.
    fn fixture_sheets_with_cache(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &mut TextureCache,
        loaded: &LoadedLevel,
        quality: TextureQuality,
    ) -> Vec<Arc<gpu::texture::GpuTexture>> {
        let mut slots = vec![textures.fallback(); loaded.level.ceiling_lights.len()];
        for sheet in &loaded.light_sheets {
            let Some(slot) = slots.get_mut(usize::try_from(sheet.slot).unwrap_or(usize::MAX))
            else {
                continue;
            };
            let (_, texture) = textures.get_or_upload_fitted(
                device,
                queue,
                &sheet.key,
                sheet.image.as_ref(),
                TextureClass::FixtureFace,
                sheet.origin,
                quality,
            );
            *slot = texture;
        }
        slots
    }

    fn upload_decal_step(&self, pending: &mut PreparedInstall) {
        if self.decal_pipeline.is_none() {
            pending.phase = UploadPhase::Dynamic;
            return;
        }
        if pending.decal_upload.is_none() {
            pending.decal_upload = Some(gpu::decals::DecalUpload::prepare(
                &pending.loaded,
                &pending.build.mesh,
            ));
        }
        if let Some(upload) = pending.decal_upload.as_mut() {
            match upload.advance(
                &self.device,
                &self.queue,
                &mut pending.textures,
                pending.graphics.textures,
                &mut pending.auxiliary_texture_budget,
            ) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    pending.upload_error = Some(error);
                    return;
                }
            }
        }
        pending.uploaded_decals = pending
            .decal_upload
            .take()
            .map(gpu::decals::DecalUpload::finish);
        pending.phase = UploadPhase::Dynamic;
    }

    pub(super) fn fitted_texture_source(
        image: &Arc<crate::engine::materials::RawImage>,
        semantic: gpu::texture::TextureSemantic,
        class: TextureClass,
        quality: TextureQuality,
        cache: &mut TextureCache,
    ) -> gpu::texture::TextureSource {
        use gpu::texture::{TextureKey, TextureSource, TextureWrap};
        TextureSource {
            key: TextureKey {
                logical: cache.model_image_key(image),
                semantic,
                class,
                level: quality,
                wrap: TextureWrap::Clamp,
            },
            image: Arc::clone(image),
            origin: crate::engine::materials::TextureOrigin::Catalog,
        }
    }

    pub(super) fn model_texture_sources(
        model: &crate::engine::gltf::PropModel,
        quality: TextureQuality,
        cache: &mut TextureCache,
    ) -> Vec<gpu::texture::TextureSource> {
        let parts: Vec<_> = model
            .submeshes
            .iter()
            .map(|part| {
                (
                    part.texture,
                    part.emission.mask,
                    part.response.fluorescence.mask,
                )
            })
            .collect();
        let mut sources = Vec::new();
        charge_model_images(&model.textures, &parts, &mut |image, semantic, class| {
            sources.push(Self::fitted_texture_source(
                image, semantic, class, quality, cache,
            ));
        });
        sources
    }

    fn append_runtime_item_sources(
        &self,
        pending: &mut PreparedInstall,
        sources: &mut Vec<gpu::texture::TextureSource>,
    ) {
        let quality = pending.graphics.textures;
        let catalog = &pending.loaded.catalog;
        // Test Map spawns its movable props after the editor preview is ready.
        // The player gets their exact sheets from the staged scene instead.
        let mut model_paths = Vec::new();
        if self.editor_ui {
            model_paths.extend(
                pending
                    .loaded
                    .level
                    .props
                    .iter()
                    .filter(|prop| prop.is_physics_movable())
                    .map(|prop| {
                        catalog
                            .get(&prop.model)
                            .model
                            .filter(|path| !path.is_empty())
                            .unwrap_or_else(|| prop.model.clone())
                    }),
            );
        }
        if !pending.loaded.level.elevators.is_empty() {
            model_paths.extend(
                crate::engine::elevator::MODEL_IDS
                    .into_iter()
                    .filter_map(|id| catalog.get(id).model),
            );
        }
        if pending
            .draws
            .as_ref()
            .is_some_and(|draws| !draws.panels.is_empty())
        {
            model_paths.extend(
                crate::engine::electrical_panel::MOVING_PARTS
                    .into_iter()
                    .map(str::to_string),
            );
        }
        for path in model_paths {
            if let Ok(asset) = pending.assets.resolve(&path) {
                let sheets =
                    Self::model_texture_sources(&asset.model, quality, &mut pending.textures);
                sources.extend(sheets);
            }
        }
    }

    fn append_character_sources(
        &self,
        pending: &mut PreparedInstall,
        sources: &mut Vec<gpu::texture::TextureSource>,
    ) {
        use gpu::texture::TextureSemantic;
        let quality = pending.graphics.textures;
        // A graphics rebuild inherits runtime actors when the world commits.
        // Plan their sheets now, before publication freezes texture growth.
        let runtime = if self.retains_playback(pending) {
            pending.retained_character_generation = Some(self.characters.runtime_generation());
            self.characters.runtime_characters()
        } else {
            pending.characters.runtime_characters()
        };
        for character in pending.characters.characters().iter().chain(runtime) {
            sources.extend(Self::model_texture_sources(
                &character.asset().model,
                quality,
                &mut pending.textures,
            ));
            if let Some(image) = character.texture() {
                sources.push(Self::fitted_texture_source(
                    image,
                    TextureSemantic::BaseColorDisplay,
                    TextureClass::Prop,
                    quality,
                    &mut pending.textures,
                ));
            }
        }
    }

    fn auxiliary_texture_sources(
        &self,
        pending: &mut PreparedInstall,
    ) -> std::collections::VecDeque<gpu::texture::TextureSource> {
        use gpu::texture::{TextureKey, TextureSemantic, TextureSource};
        let quality = pending.graphics.textures;
        let mut sources = Vec::new();
        self.append_character_sources(pending, &mut sources);
        // Fresh installs moved the prepared sources into the incoming scene.
        let doors = pending
            .dynamic
            .as_ref()
            .and_then(|dynamic| dynamic.level.as_ref())
            .map(|level| &level.door_sources)
            .or_else(|| pending.draws.as_ref().map(|draws| &draws.doors));
        for (_, models) in doors.into_iter().flatten() {
            sources.extend(models.textures.iter().map(|image| {
                Self::fitted_texture_source(
                    image,
                    TextureSemantic::BaseColorDisplay,
                    TextureClass::Prop,
                    quality,
                    &mut pending.textures,
                )
            }));
        }
        self.append_runtime_item_sources(pending, &mut sources);
        if let Some(draws) = &pending.draws {
            let start = sources.len();
            for asset in &draws.spawns.models {
                sources.extend(Self::model_texture_sources(
                    &asset.model,
                    quality,
                    &mut pending.textures,
                ));
            }
            for image in &draws.spawns.appearances {
                sources.push(Self::fitted_texture_source(
                    image,
                    TextureSemantic::BaseColorDisplay,
                    TextureClass::Prop,
                    quality,
                    &mut pending.textures,
                ));
            }
            // These catalog sheets have no draws to hold them until a later
            // spawn. Keep their admitted keys live even if another source
            // emits the same sheet earlier in the queue.
            pending
                .textures
                .retain_templates(sources.iter().skip(start));
        }
        if let Some(dynamic) = &pending.dynamic {
            let scene = dynamic
                .level
                .as_ref()
                .map_or(&self.dynamic, |level| &level.scene);
            for object in scene.objects() {
                let mesh = object.mesh();
                let parts: Vec<_> = mesh
                    .submeshes
                    .iter()
                    .map(|part| {
                        (
                            part.texture,
                            part.emission.mask,
                            part.response.fluorescence.mask,
                        )
                    })
                    .collect();
                charge_model_images(&mesh.textures, &parts, &mut |image, semantic, class| {
                    sources.push(Self::fitted_texture_source(
                        image,
                        semantic,
                        class,
                        quality,
                        &mut pending.textures,
                    ));
                });
            }
        }
        for material in pending
            .draws
            .iter()
            .flat_map(|draws| draws.effects.textures())
        {
            let texture = &material.texture;
            sources.push(TextureSource {
                key: TextureKey::new(texture, TextureSemantic::BaseColorDisplay, quality),
                image: Arc::clone(&texture.image),
                origin: texture.origin,
            });
        }
        let mut seen = std::collections::HashSet::new();
        sources.retain(|source| {
            seen.insert((
                source.key.clone(),
                source.origin == crate::engine::materials::TextureOrigin::Pack,
            ))
        });
        for source in &sources {
            if !pending.textures.planned_source(source) {
                let _new = pending.auxiliary_images.insert(source.key.clone());
            }
        }
        pending.commit_images.clone_from(&sources);
        Self::append_batch_sources(pending, &mut sources, &mut seen);
        sources.into()
    }

    fn append_batch_sources(
        pending: &mut PreparedInstall,
        sources: &mut Vec<gpu::texture::TextureSource>,
        seen: &mut std::collections::HashSet<(gpu::texture::TextureKey, bool)>,
    ) {
        let quality = pending.graphics.textures;
        // The prop builder consumes the exact same ordered batch list. Queue
        // only missing, distinct sheets and count their first use as an upload.
        if let Some(props) = &mut pending.props {
            for batch in &pending.build.batches {
                if !props.uses_batch(batch) {
                    continue;
                }
                let parts: Vec<_> = batch
                    .submeshes
                    .iter()
                    .map(|part| {
                        (
                            part.texture,
                            part.emission.mask,
                            part.response.fluorescence.mask,
                        )
                    })
                    .collect();
                charge_model_images(&batch.textures, &parts, &mut |image, semantic, class| {
                    let source = Self::fitted_texture_source(
                        image,
                        semantic,
                        class,
                        quality,
                        &mut pending.textures,
                    );
                    if seen.insert((source.key.clone(), false))
                        && !pending
                            .textures
                            .upload_is_cached(&source.key, source.origin)
                    {
                        props.stage_sheet(&source.key);
                        sources.push(source);
                    }
                });
            }
        }
    }

    /// False means every sky request has settled (including optional failures).
    fn upload_sky_step(&self, pending: &mut PreparedInstall) -> bool {
        if let Some(plan) = pending.sky_plan.as_ref() {
            while let Some(source) = plan.sources.get(pending.sky_cursor) {
                if let Some(texture) = pending.textures.prepared_texture(&source.key) {
                    if let Err(error) = pending.auxiliary_texture_budget.charge(
                        &pending.textures,
                        &source.key,
                        crate::engine::materials::TextureOrigin::Catalog,
                        texture.meta().resident_bytes,
                    ) {
                        pending.upload_error = Some(error);
                        return true;
                    }
                    pending.textures.allow_auxiliary(
                        &source.key,
                        crate::engine::materials::TextureOrigin::Catalog,
                        texture.meta().resident_bytes,
                    );
                    pending.sky_cursor = pending.sky_cursor.saturating_add(1);
                    continue;
                }
                match gpu::texture::TextureJob::start_sky(
                    source.clone(),
                    self.device.limits().max_texture_dimension_2d,
                ) {
                    Ok(Some(job)) => {
                        // The panorama and its sun/moon discs share this budget.
                        // Disc samplers use a different texture class.
                        let _new = pending.auxiliary_images.insert(source.key.clone());
                        pending.texture_job = Some(job);
                        pending.sky_cursor = pending.sky_cursor.saturating_add(1);
                    }
                    Ok(None) => {}
                    Err(error) => pending.upload_error = Some(error),
                }
                return true;
            }
        }
        if let Some(plan) = pending.sky_plan.take() {
            pending.uploaded_sky = plan.finish(&pending.textures);
        }
        false
    }

    fn upload_auxiliary_step(&mut self, pending: &mut PreparedInstall) {
        if pending.auxiliary_sources.is_none() {
            let _sources = crate::engine::perf::workload::span("auxiliary", 1);
            pending.auxiliary_sources = Some(self.auxiliary_texture_sources(pending));
            return;
        }
        if self.advance_texture_job(pending) {
            return;
        }
        let Some(sources) = pending.auxiliary_sources.as_mut() else {
            return;
        };
        // Auxiliary sources are already unique. Leave cached charges, sky
        // work and the phase transition in order behind the current upload.
        let overlap = !pending.texture_ready.is_empty();
        if overlap && sources.is_empty() {
            return;
        }
        while sources.front().is_some_and(|source| {
            pending
                .textures
                .upload_is_cached(&source.key, source.origin)
        }) {
            if overlap {
                return;
            }
            let Some(source) = sources.pop_front() else {
                break;
            };
            if pending.auxiliary_images.contains(&source.key) {
                let edge = source
                    .key
                    .level
                    .edge()
                    .min(self.device.limits().max_texture_dimension_2d);
                let bytes = gpu::texture::mip_chain_bytes(&source.image, edge);
                if let Err(error) = pending.auxiliary_texture_budget.charge(
                    &pending.textures,
                    &source.key,
                    source.origin,
                    bytes,
                ) {
                    pending.upload_error = Some(error);
                    return;
                }
                pending
                    .textures
                    .allow_auxiliary(&source.key, source.origin, bytes);
            }
        }
        if sources.is_empty() {
            if self.upload_sky_step(pending) {
                return;
            }
            match self.prepare_install_pipelines(pending) {
                Ok(true) => pending.phase = UploadPhase::Props,
                Ok(false) => {
                    let _wait = crate::engine::perf::workload::span("install_pipeline_wait", 1);
                }
                Err(error) => pending.upload_error = Some(error),
            }
            return;
        }
        match gpu::texture::TextureJob::start_batch(
            sources,
            &pending.textures,
            self.device.limits().max_texture_dimension_2d,
        ) {
            Ok(job) => pending.texture_job = job,
            Err(error) => pending.upload_error = Some(error),
        }
    }
}
