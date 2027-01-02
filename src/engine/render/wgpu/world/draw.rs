//! Encode static ranges, rigid instances, moving meshes, characters and props.

use super::super as gpu;
use super::transparency::{CharacterDraw, TransparentEntry, selected_slots};
use super::visibility::VisibleInstances;
use super::{WorldDrawTotals, WorldEncodeInputs, WorldPipeline, specialized_instances};
use crate::engine::render::cpu::materials::BatchPass;
use crate::engine::render::cpu::mesh::MaterialIndex;
use gpu::character::CharacterPass;
use gpu::surface::DEPTH_FORMAT;

fn bind_rigid_geometry<'a>(
    pass: &mut wgpu::RenderPass<'a>,
    dynamic: &'a gpu::dynamic::WgpuDynamic,
    object_part: (usize, usize),
    bind: bool,
) -> Option<std::ops::Range<u32>> {
    let (object, submesh) = object_part;
    let (vertices, indices, first, count) = dynamic.geometry(object, submesh)?;
    if bind {
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint16);
    }
    Some(first..first.checked_add(count)?)
}

fn encode_prop_runs(
    pass: &mut wgpu::RenderPass<'_>,
    inputs: WorldEncodeInputs<'_>,
    chunk: &gpu::props::PropChunk,
    draw: &gpu::props::PropDraw,
) -> WorldDrawTotals {
    let mut totals = WorldDrawTotals::default();
    let Some(end) = draw.index_start.checked_add(draw.index_count) else {
        return totals;
    };
    let visible = |slot: u32| {
        !inputs.cull
            || chunk.shared.as_ref().is_none_or(|shared| {
                shared
                    .bounds
                    .get(usize::try_from(slot).unwrap_or(usize::MAX))
                    .is_none_or(|bounds| inputs.frame.visible(bounds))
            })
    };
    let mut cursor = draw.instances.start;
    while cursor < draw.instances.end {
        if !visible(cursor) {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let first = cursor;
        cursor = cursor.saturating_add(1);
        while cursor < draw.instances.end && visible(cursor) {
            cursor = cursor.saturating_add(1);
        }
        pass.draw_indexed(draw.index_start..end, 0, first..cursor);
        let count = usize::try_from(cursor.saturating_sub(first)).unwrap_or(usize::MAX);
        totals.visible_indices = totals.visible_indices.saturating_add(
            usize::try_from(draw.index_count)
                .unwrap_or(usize::MAX)
                .saturating_mul(count),
        );
        totals.draw_calls = totals.draw_calls.saturating_add(1);
        totals.visible_batches = totals.visible_batches.saturating_add(count);
        totals.visible_vertices = totals.visible_vertices.saturating_add(
            usize::try_from(draw.vertex_count)
                .unwrap_or(usize::MAX)
                .saturating_mul(count),
        );
    }
    totals
}

impl WorldPipeline {
    /// Encodes the opaque extras spliced after the static opaque class, in the
    /// reference body order: props, then dynamic objects, then characters.
    pub(super) fn encode_extra_class<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        emission_only: bool,
        wanted: BatchPass,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        if let Some(props) = inputs.props {
            totals.absorb(self.encode_props(pass, inputs, props, emission_only, wanted, None));
        }
        if let Some(dynamic) = inputs.dynamic {
            totals.absorb(self.encode_dynamic(pass, inputs, dynamic, emission_only, wanted, None));
        }
        if let Some(characters) = inputs.characters {
            totals.absorb(self.encode_characters(pass, inputs, characters, emission_only, wanted));
        }
        totals
    }

    /// Select the dynamic pipeline for the material's alpha class and pass.
    /// Each instance binds its placement and the same live environment as the world.
    fn bind_dynamic_pipeline<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        dynamic: &'a gpu::dynamic::WgpuDynamic,
        object_part: (usize, usize),
        state: (BatchPass, bool),
        group: Option<&'a gpu::dynamic::RigidInstanceGroup>,
    ) {
        let (object, submesh) = object_part;
        let (wanted, emission_only) = state;
        if let Some(instances) = group {
            pass.set_pipeline(self.rigid_pipeline_for(
                wanted,
                emission_only,
                dynamic.submesh_double_sided(object, submesh),
                dynamic.culling_reflected(object),
            ));
            pass.set_bind_group(5, &instances.instances.binding, &[]);
        } else {
            pass.set_pipeline(self.entity_pipeline_for(
                wanted,
                emission_only,
                dynamic.submesh_double_sided(object, submesh),
                dynamic.culling_reflected(object),
            ));
        }
    }

    /// The first-person pair shares ordinary material/light response, but owns
    /// a separate depth pass and never submits world or capture geometry.
    pub fn encode_view_tool<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        dynamic: &'a gpu::dynamic::WgpuDynamic,
    ) -> WorldDrawTotals {
        let mut totals = self.encode_dynamic(pass, inputs, dynamic, false, BatchPass::Opaque, None);
        totals.absorb(self.encode_dynamic(pass, inputs, dynamic, false, BatchPass::Cutout, None));
        // Only the map-granted tool view draws arms, using its private depth.
        let Some(characters) = inputs.characters else {
            return totals;
        };
        let Some(character) = characters.view_arm_character() else {
            return totals;
        };
        for wanted in [BatchPass::Opaque, BatchPass::Cutout] {
            if characters.has_submesh_pass(character, wanted) {
                self.bind_character_state(pass, false, wanted, inputs.refraction);
                totals.absorb(self.encode_character_submeshes(
                    pass,
                    WorldEncodeInputs {
                        cull: false,
                        ..inputs
                    },
                    characters,
                    CharacterDraw {
                        character,
                        span: None,
                    },
                    CharacterPass::FirstPerson,
                    wanted,
                ));
            }
        }
        totals
    }

    pub(super) fn encode_dynamic<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        dynamic: &'a gpu::dynamic::WgpuDynamic,
        emission_only: bool,
        wanted: BatchPass,
        selected: Option<&[TransparentEntry]>,
    ) -> WorldDrawTotals {
        let _work = crate::engine::perf::workload::span("encode_dynamic", dynamic.object_count());
        let mut totals = WorldDrawTotals::default();
        pass.set_pipeline(if emission_only {
            self.emission_pipeline_for(wanted)
        } else {
            self.pipeline_for(wanted)
        });
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        let (mut bound_texture, mut bound_material) = (None, None);
        let mut scratch = VisibleInstances::default();
        for slot in selected_slots(selected, dynamic.object_count()) {
            let Some(submission) = dynamic.submission(slot) else {
                continue;
            };
            let object = submission.object;
            if self.programs.format == DEPTH_FORMAT && !dynamic.occludes(object) {
                continue;
            }
            let visible = if let Some((index, group)) = submission.group {
                if wanted != BatchPass::Opaque && specialized_instances() {
                    continue;
                }
                let runs = inputs.rigid_runs(dynamic, index, &group.objects, &mut scratch);
                if runs.count == 0 {
                    continue;
                }
                Some(runs)
            } else {
                if !inputs.visible(&submission.bounds, |v| v.dynamic.get(object)) {
                    continue;
                }
                None
            };
            pass.set_bind_group(3, submission.environment, &[]);
            let mut geometry_bound = false;
            let before_draws = totals.draw_calls;
            for submesh in 0..dynamic.submesh_count(object) {
                if dynamic.submesh_pass(object, submesh) != Some(wanted) {
                    continue;
                }
                if emission_only
                    && wanted != BatchPass::Translucent
                    && !dynamic.submesh_emissive(object, submesh)
                {
                    continue;
                }
                self.bind_dynamic_pipeline(
                    pass,
                    dynamic,
                    (object, submesh),
                    (wanted, emission_only),
                    submission.group.map(|(_, group)| group),
                );
                totals.emissive_visible |= dynamic.submesh_emissive(object, submesh);
                let Some(material_slot) = dynamic.material_slot(object, submesh) else {
                    continue;
                };
                if bound_material != Some(material_slot) {
                    let Some(material) = dynamic.material(material_slot) else {
                        continue;
                    };
                    pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
                    totals.material_binds = totals.material_binds.saturating_add(1);
                    bound_material = Some(material_slot);
                }
                let Some(texture) = dynamic.submesh_texture(object, submesh) else {
                    continue;
                };
                let binding = texture.bind_group(inputs.filtering);
                if bound_texture != Some(binding) {
                    pass.set_bind_group(1, binding, &[]);
                    totals.texture_binds = totals.texture_binds.saturating_add(1);
                    bound_texture = Some(binding);
                }
                let Some(indices) =
                    bind_rigid_geometry(pass, dynamic, (object, submesh), !geometry_bound)
                else {
                    continue;
                };
                geometry_bound = true;
                if let Some(runs) = visible {
                    totals.absorb(runs.encode(pass, indices));
                } else {
                    totals.visible_indices = totals.visible_indices.saturating_add(indices.len());
                    pass.draw_indexed(indices, 0, 0..1);
                    totals.draw_calls = totals.draw_calls.saturating_add(1);
                    totals.visible_batches = totals.visible_batches.saturating_add(1);
                }
            }
            let visible_instances = visible.map_or(1, |runs| runs.count);
            totals.record_object_vertices(
                before_draws,
                dynamic
                    .object_vertex_count(object)
                    .saturating_mul(visible_instances),
            );
        }
        totals.dynamic_draws = totals.draw_calls;
        totals
    }

    pub(super) fn character_pass(&self, handheld: bool, emission_only: bool) -> CharacterPass {
        if self.programs.format == DEPTH_FORMAT {
            if handheld {
                CharacterPass::FlashlightShadow
            } else {
                CharacterPass::Shadow
            }
        } else if emission_only {
            CharacterPass::Emission
        } else {
            CharacterPass::Surface
        }
    }

    /// Encodes the frame's character submeshes of one pass.
    ///
    /// One draw per character per primitive, culled by the character's
    /// world-space bounds. Each character binds its own group-3 environment,
    /// which carries the placement matrix and the instance opacity; its vertex
    /// buffer already holds the CPU-skinned model-space pose, so the shader
    /// path is exactly the prop path. `emission_only` is the emissive pass, and
    /// `wanted` filters the submesh's actual opaque/cutout alpha class; the translucent pass
    /// enters through [`Self::encode_transparency`].
    fn encode_characters<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        characters: &'a gpu::character::WgpuCharacters,
        emission_only: bool,
        wanted: BatchPass,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        self.bind_character_state(pass, emission_only, wanted, inputs.refraction);
        let kind = self.character_pass(inputs.handheld, emission_only);
        for character in 0..characters.character_count() {
            totals.absorb(self.encode_character_submeshes(
                pass,
                inputs,
                characters,
                CharacterDraw {
                    character,
                    span: None,
                },
                kind,
                wanted,
            ));
        }
        totals
    }

    /// Binds the character pass's pipeline and its frame-level groups.
    pub(super) fn bind_character_state<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        emission_only: bool,
        wanted: BatchPass,
        water: bool,
    ) {
        if emission_only {
            pass.set_pipeline(self.emission_pipeline_for(wanted));
        } else {
            pass.set_pipeline(self.pipeline_for(wanted));
        }
        self.bind_camera(pass, water);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
    }

    fn character_pipeline_for(
        &self,
        characters: &gpu::character::WgpuCharacters,
        part: (usize, usize),
        state: (BatchPass, bool),
    ) -> &wgpu::RenderPipeline {
        let (character, submesh) = part;
        let (wanted, emission) = state;
        let sided = characters.submesh_double_sided(character, submesh);
        let reflected = characters.culling_reflected(character);
        self.entity_pipeline_for(wanted, emission, sided, reflected)
    }

    /// Encodes one character's submeshes of one pass.
    ///
    /// Each primitive selects its material-sidedness pipeline; frame-level
    /// camera and light groups were bound by the caller.
    pub(super) fn encode_character_submeshes<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        characters: &'a gpu::character::WgpuCharacters,
        selection: CharacterDraw,
        kind: CharacterPass,
        wanted: BatchPass,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        let emission_only = kind == CharacterPass::Emission;
        if let Some(span) = selection.span.filter(|span| span.batch.is_some()) {
            return self.encode_character_blend_batch(
                pass,
                inputs,
                characters,
                (selection.character, span),
                emission_only,
            );
        }
        let character = selection.character;
        let Some(bounds) = characters.world_bounds(character) else {
            return totals;
        };
        if !inputs.visible(&bounds, |v| v.characters.get(character)) {
            return totals;
        }
        let Some(environment) = characters.environment(character) else {
            return totals;
        };
        pass.set_bind_group(3, environment, &[]);
        let mut bound_texture: Option<usize> = None;
        let mut bound_material: Option<usize> = None;
        let mut bound_geometry: Option<usize> = None;
        let range = selection.span.map_or_else(
            || 0..characters.submesh_count(character),
            |span| span.submesh..span.submesh.saturating_add(1),
        );
        for submesh in range {
            if characters.submesh_pass(character, submesh) != Some(wanted) {
                continue;
            }
            if emission_only
                && wanted != BatchPass::Translucent
                && !characters.submesh_emissive(character, submesh)
            {
                continue;
            }
            let Some((vertex_buffer, index_buffer, first_index, index_count)) =
                selection.span.map_or_else(
                    || characters.geometry(character, submesh, kind),
                    |span| {
                        characters
                            .transparent_geometry(character)
                            .map(|(vertices, indices)| {
                                (vertices, indices, span.first_index, span.index_count)
                            })
                    },
                )
            else {
                continue;
            };
            pass.set_pipeline(self.character_pipeline_for(
                characters,
                (character, submesh),
                (wanted, emission_only),
            ));
            totals.emissive_visible |= characters.submesh_emissive(character, submesh);
            let Some(material_slot) = characters.material_slot(character, submesh) else {
                continue;
            };
            if bound_material != Some(material_slot) {
                let Some(material) = characters.material(material_slot) else {
                    continue;
                };
                pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
                totals.material_binds = totals.material_binds.saturating_add(1);
                bound_material = Some(material_slot);
            }
            if bound_texture != Some(material_slot) {
                let Some(texture) = characters.submesh_texture(character, submesh) else {
                    continue;
                };
                pass.set_bind_group(1, texture.bind_group(inputs.filtering), &[]);
                totals.texture_binds = totals.texture_binds.saturating_add(1);
                bound_texture = Some(material_slot);
            }
            if bound_geometry != Some(character) {
                pass.set_vertex_buffer(0, vertex_buffer.slice(..));
                pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                bound_geometry = Some(character);
            }
            let Some(end) = first_index.checked_add(index_count) else {
                continue;
            };
            pass.draw_indexed(first_index..end, 0, 0..1);
            totals.visible_indices = totals
                .visible_indices
                .saturating_add(usize::try_from(index_count).unwrap_or(usize::MAX));
            totals.draw_calls = totals.draw_calls.saturating_add(1);
            totals.visible_batches = totals.visible_batches.saturating_add(1);
        }
        // Split runs still represent one visible character, not a new copy of
        // all its vertices for every material/overlap boundary.
        if selection.span.is_none_or(|span| span.first_index == 0) {
            totals.record_object_vertices(0, characters.character_vertex_count(character));
        }
        totals
    }

    fn encode_character_blend_batch<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        characters: &'a gpu::character::WgpuCharacters,
        selected: (usize, gpu::character::CharacterSpan),
        emission: bool,
    ) -> WorldDrawTotals {
        let (character, span) = selected;
        let mut totals = WorldDrawTotals::default();
        let Some(batch) = span.batch.and_then(|slot| characters.blend_batch(slot)) else {
            return totals;
        };
        let Some(pipeline) = self
            .programs
            .character_blend
            .get()
            .and_then(Option::as_ref)
            .and_then(|pipelines| pipelines.get(usize::from(emission)))
        else {
            return totals;
        };
        let (Some(material), Some(texture)) = (
            characters
                .material_slot(character, 0)
                .and_then(|slot| characters.material(slot)),
            characters.submesh_texture(character, 0),
        ) else {
            return totals;
        };
        let Some(end) = span.first_index.checked_add(span.index_count) else {
            return totals;
        };
        pass.set_pipeline(pipeline);
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(1, texture.bind_group(inputs.filtering), &[]);
        pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
        pass.set_bind_group(3, &batch.binding, &[]);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        pass.set_vertex_buffer(0, batch.vertices.slice(..));
        pass.set_vertex_buffer(1, batch.attributes.slice(..));
        pass.set_index_buffer(batch.indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(span.first_index..end, 0, 0..1);
        totals.draw_calls = 1;
        totals.visible_batches = 1;
        totals.texture_binds = 1;
        totals.material_binds = 1;
        totals.visible_indices = usize::try_from(span.index_count).unwrap_or(usize::MAX);
        totals.emissive_visible = batch.emissive;
        if span.first_index == 0 {
            totals.visible_vertices = batch.visible_vertices;
        }
        totals
    }

    /// Encodes the frame's prop draws.
    ///
    /// One draw per submesh, culled by its conservative draw bounds, with the prop's own
    /// clamped sheet on group 1 and its plain `(sheet, emission, alpha)`
    /// material on group 2. `emission_only` is the emissive pass: only submeshes
    /// whose material emits are submitted. A submesh whose glTF material is
    /// alpha-masked switches to the cutout pipeline; everything else stays
    /// opaque.
    pub(super) fn encode_props<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        props: &'a gpu::props::WgpuProps,
        emission_only: bool,
        wanted: BatchPass,
        selected: Option<&[TransparentEntry]>,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        let mut bound_pipeline: Option<(BatchPass, bool)> = None;
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(3, inputs.environment, &[]);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        let mut bound_chunk: Option<usize> = None;
        let mut bound_texture: Option<usize> = None;
        let mut bound_material: Option<usize> = None;
        let draws = props.draws();
        let slots = selected_slots(selected, draws.len());
        for (index, draw) in slots
            .filter_map(|index| draws.get(index).map(|draw| (index, draw)))
            .filter(|(_, draw)| draw.pass == wanted)
        {
            if draw.index_count == 0 {
                continue;
            }
            if self.programs.format == DEPTH_FORMAT && !draw.casts_shadow {
                continue;
            }
            let emissive = props
                .material(draw.material)
                .is_some_and(gpu::material::GpuMaterial::is_emissive);
            if emission_only && wanted != BatchPass::Translucent && !emissive {
                continue;
            }
            if !inputs.visible(&draw.bounds, |v| v.props.get(index)) {
                continue;
            }
            let Some(chunk) = props.chunk(draw.chunk) else {
                continue;
            };
            let instanced = chunk.shared.is_some();
            if bound_pipeline != Some((draw.pass, instanced)) {
                if instanced {
                    pass.set_pipeline(self.prop_pipeline_for(draw.pass, emission_only));
                } else {
                    pass.set_pipeline(self.entity_pipeline_for(
                        draw.pass,
                        emission_only,
                        true,
                        None,
                    ));
                }
                bound_pipeline = Some((draw.pass, instanced));
                bound_chunk = None;
                bound_texture = None;
                bound_material = None;
            }
            totals.emissive_visible |= emissive;
            if bound_material != Some(draw.material) {
                let Some(material) = props.material(draw.material) else {
                    continue;
                };
                pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
                totals.material_binds = totals.material_binds.saturating_add(1);
                bound_material = Some(draw.material);
            }
            if bound_texture != Some(draw.texture) {
                let Some(texture) = props.texture(draw.texture) else {
                    continue;
                };
                pass.set_bind_group(1, texture.bind_group(inputs.filtering), &[]);
                totals.texture_binds = totals.texture_binds.saturating_add(1);
                bound_texture = Some(draw.texture);
            }
            if bound_chunk != Some(draw.chunk) {
                pass.set_vertex_buffer(0, chunk.vertex_buffer.slice(..));
                pass.set_index_buffer(chunk.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                if let Some(shared) = &chunk.shared {
                    pass.set_bind_group(5, &shared.binding, &[]);
                }
                bound_chunk = Some(draw.chunk);
            }
            totals.absorb(encode_prop_runs(pass, inputs, chunk, draw));
        }
        totals
    }

    /// Encodes one pass's surviving draws.
    pub(super) fn encode_class<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        indices: impl Iterator<Item = u32>,
        pass_kind: BatchPass,
        emission_only: bool,
        resolved_sheet: Option<(u32, MaterialIndex)>,
    ) -> WorldDrawTotals {
        let mut draws = indices.peekable();
        if draws.peek().is_none() {
            return WorldDrawTotals::default();
        }
        let geometry = inputs.geometry;
        let materials = inputs.materials;
        let textures = inputs.textures;
        let filtering = inputs.filtering;
        let mut totals = WorldDrawTotals::default();
        let ordinary =
            self.architecture_pipeline(pass_kind, geometry.editor_cutaway, emission_only);
        pass.set_pipeline(ordinary);
        let sheet = resolved_sheet.zip(self.programs.models.water_sheet.as_ref());
        let mut using_sheet = false;
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(3, inputs.environment, &[]);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        let mut bound_chunk: Option<usize> = None;
        let mut bound_texture: Option<usize> = None;
        let mut bound_material: Option<usize> = None;
        for index in draws {
            let Ok(vertex_index) = usize::try_from(index) else {
                continue;
            };
            let Some(draw) = geometry.draws.get(vertex_index) else {
                continue;
            };
            if let Some((key, program)) = sheet {
                let covered = draw.water_sheet() == Some(key);
                if using_sheet != covered {
                    pass.set_pipeline(if covered { program } else { ordinary });
                    using_sheet = covered;
                }
            }
            if draw.index_count == 0
                || (self.programs.format == DEPTH_FORMAT && !draw.surface_key().casts_shadow())
            {
                continue;
            }
            if !inputs.visible(&draw.bounds, |v| v.world.get(vertex_index)) {
                continue;
            }
            let Some(material_slot) = materials.slot_for_draw(vertex_index) else {
                continue;
            };
            // The mirror's own surface is left out of its reflection image,
            // exactly like the reference's `is_capture_mirror`: it is the
            // nearest thing to the mirrored camera and would otherwise fill the
            // image with the mirror's own colour.
            if let Some(plane) = inputs.capture_plane
                && materials.material_plane(material_slot) == Some(plane)
            {
                continue;
            }
            if emission_only
                && pass_kind != BatchPass::Translucent
                && !materials.is_emissive(material_slot)
            {
                continue;
            }
            if bound_material != Some(material_slot) {
                let Some(material) = materials.entry(material_slot) else {
                    continue;
                };
                pass.set_bind_group(2, material.bind_group(filtering), &[]);
                totals.material_binds = totals.material_binds.saturating_add(1);
                totals.emissive_visible |= material.is_emissive();
                bound_material = Some(material_slot);
            }
            let Some(slot) = textures.slot_for_draw(vertex_index) else {
                continue;
            };
            if bound_texture != Some(slot) {
                let Some(texture) = textures.entry(slot) else {
                    continue;
                };
                pass.set_bind_group(1, texture.bind_group(filtering), &[]);
                totals.texture_binds = totals.texture_binds.saturating_add(1);
                bound_texture = Some(slot);
            }
            if bound_chunk != Some(draw.chunk) {
                let Some(chunk) = geometry.chunks.get(draw.chunk) else {
                    continue;
                };
                pass.set_vertex_buffer(0, chunk.vertex_buffer.slice(..));
                pass.set_index_buffer(chunk.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                bound_chunk = Some(draw.chunk);
            }
            let Some(end) = draw.index_start.checked_add(draw.index_count) else {
                continue;
            };
            pass.draw_indexed(draw.index_start..end, 0, 0..1);
            totals.visible_indices = totals
                .visible_indices
                .saturating_add(usize::try_from(draw.index_count).unwrap_or(usize::MAX));
            totals.draw_calls = totals.draw_calls.saturating_add(1);
            totals.visible_batches = totals.visible_batches.saturating_add(1);
            totals.visible_vertices = totals
                .visible_vertices
                .saturating_add(usize::try_from(draw.vertex_count).unwrap_or(usize::MAX));
        }
        totals
    }
}
