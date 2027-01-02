//! Order all transparent families together and encode consecutive runs without reordering.

use super::super as gpu;
use super::{WorldDrawTotals, WorldEncodeInputs, WorldPipeline};
use crate::engine::render::cpu::materials::BatchPass;
use crate::engine::render::cpu::mesh::MaterialIndex;
use gpu::surface::DEPTH_FORMAT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransparentItem {
    World(u32),
    Prop(usize),
    Dynamic(usize),
    Character(CharacterDraw),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CharacterDraw {
    pub(super) character: usize,
    pub(super) span: Option<gpu::character::CharacterSpan>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TransparentEntry {
    item: TransparentItem,
    distance: f32,
    ordinal: usize,
}

pub(super) fn selected_slots(
    selected: Option<&[TransparentEntry]>,
    count: usize,
) -> impl Iterator<Item = usize> {
    (0..selected.map_or(count, <[_]>::len)).filter_map(move |slot| {
        let Some(run) = selected else {
            return Some(slot);
        };
        match run.get(slot)?.item {
            TransparentItem::Prop(index) | TransparentItem::Dynamic(index) => Some(index),
            TransparentItem::World(_) | TransparentItem::Character(_) => None,
        }
    })
}

fn transparency_order(left: &TransparentEntry, right: &TransparentEntry) -> std::cmp::Ordering {
    right
        .distance
        .total_cmp(&left.distance)
        .then_with(|| left.ordinal.cmp(&right.ordinal))
}

fn sort_transparency(items: &mut [TransparentEntry]) {
    // Exact original stable ties without an allocating stable-sort workspace.
    items.sort_unstable_by(transparency_order);
}

/// Merge only adjacent triangles of the same instance and material, after the
/// global sort. An intervening pane, water range or different actor breaks a run.
fn coalesce_character_triangles(items: &mut Vec<TransparentEntry>) {
    let mut written = 0_usize;
    for read in 0..items.len() {
        let Some(entry) = items.get(read).copied() else {
            continue;
        };
        if let TransparentItem::Character(next) = entry.item
            && let Some(previous) = written
                .checked_sub(1)
                .and_then(|index| items.get_mut(index))
            && let TransparentItem::Character(current) = &mut previous.item
            && (current.character == next.character
                || current.span.is_some_and(|span| {
                    span.batch.is_some()
                        && next
                            .span
                            .is_some_and(|next_span| next_span.batch == span.batch)
                }))
            && let (Some(current_span), Some(next_span)) = (&mut current.span, next.span)
            && current_span.append(next_span)
        {
            continue;
        }
        if let Some(target) = items.get_mut(written) {
            *target = entry;
        }
        written = written.saturating_add(1);
    }
    items.truncate(written);
}

/// Keep the exact view and geometry with their draw order. Borrowing the
/// scratch prevents another view from replacing it between passes.
pub(in crate::engine::render::wgpu) struct PreparedTransparency<'a> {
    pub(super) inputs: WorldEncodeInputs<'a>,
    items: std::cell::RefMut<'a, Vec<TransparentEntry>>,
    resolved_sheet: Option<(u32, MaterialIndex)>,
}

impl PreparedTransparency<'_> {
    /// One horizontal sheet has a single world position per covered pixel.
    /// Give that sheet the last write in the unblended receiver pass only.
    /// Other layers retain the checked, forward fallback at intersections.
    pub(in crate::engine::render::wgpu) fn resolve_layers(
        &mut self,
        water: bool,
        encode: impl FnOnce(&Self) -> wgpu::LoadOp<f32>,
    ) {
        let draws = &self.inputs.geometry.draws;
        let sheet = |entry: &TransparentEntry| {
            let TransparentItem::World(index) = entry.item else {
                return None;
            };
            draws.get(usize::try_from(index).ok()?)?.water_sheet()
        };
        let chosen = if water && !self.inputs.geometry.editor_cutaway {
            self.items.iter().rev().find_map(sheet)
        } else {
            None
        };
        let Some(key) = chosen else {
            let _ = encode(self);
            return;
        };
        let preferred = |item: &TransparentEntry| sheet(item) == Some(key);
        let reorder = !self.items.is_sorted_by_key(preferred);
        if reorder {
            self.items.sort_unstable_by(|a, b| {
                preferred(a)
                    .cmp(&preferred(b))
                    .then_with(|| transparency_order(a, b))
            });
        }
        if matches!(encode(self), wgpu::LoadOp::Load) {
            self.resolved_sheet = Some(key);
        }
        if reorder {
            sort_transparency(&mut self.items);
        }
    }

    pub(in crate::engine::render::wgpu) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(in crate::engine::render::wgpu) fn has_non_water(&self) -> bool {
        self.items.iter().any(|entry| match entry.item {
            TransparentItem::World(index) => usize::try_from(index)
                .ok()
                .and_then(|i| self.inputs.geometry.draws.get(i))
                .is_none_or(|draw| !draw.water_only),
            TransparentItem::Prop(_)
            | TransparentItem::Dynamic(_)
            | TransparentItem::Character(_) => true,
        })
    }
}

impl WorldPipeline {
    /// The receiver, scene and emission passes share one order across all families.
    /// Animated BLEND triangles join the global order; other families retain
    /// their existing spatial ranges. Intersecting triangles still need splitting.
    pub(in crate::engine::render::wgpu) fn prepare_transparency<'a>(
        &'a self,
        inputs: WorldEncodeInputs<'a>,
    ) -> PreparedTransparency<'a> {
        let mut items = self.transparent_scratch.borrow_mut();
        Self::transparent_items(inputs, &mut items, self.programs.format == DEPTH_FORMAT);
        // Depth writes only need coverage. Shadow entries include whole posed
        // submeshes, never the per-triangle spans used by the colour order.
        if self.programs.format != DEPTH_FORMAT {
            sort_transparency(&mut items);
            coalesce_character_triangles(&mut items);
        }
        PreparedTransparency {
            inputs,
            items,
            resolved_sheet: None,
        }
    }

    pub(in crate::engine::render::wgpu) fn encode_prepared_transparency<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        prepared: &PreparedTransparency<'a>,
        refraction: bool,
    ) -> WorldDrawTotals {
        let inputs = WorldEncodeInputs {
            refraction,
            ..prepared.inputs
        };
        self.encode_transparent_items(pass, inputs, prepared, false)
    }

    pub(super) fn encode_transparent_items<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        prepared: &PreparedTransparency<'a>,
        emission_only: bool,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        // Each run borrows the sorted stream in place. Family-local slot numbers
        // never cross a pipeline family boundary, and no draw changes position.
        for run in prepared
            .items
            .chunk_by(|a, b| std::mem::discriminant(&a.item) == std::mem::discriminant(&b.item))
        {
            let Some(first) = run.first() else { continue };
            match first.item {
                TransparentItem::World(_) => totals.absorb(self.encode_class(
                    pass,
                    inputs,
                    run.iter().filter_map(|entry| {
                        if let TransparentItem::World(index) = entry.item {
                            Some(index)
                        } else {
                            None
                        }
                    }),
                    BatchPass::Translucent,
                    emission_only,
                    prepared.resolved_sheet.filter(|_| !emission_only),
                )),
                TransparentItem::Prop(_) => {
                    if let Some(props) = inputs.props {
                        totals.absorb(self.encode_props(
                            pass,
                            inputs,
                            props,
                            emission_only,
                            BatchPass::Translucent,
                            Some(run),
                        ));
                    }
                }
                TransparentItem::Dynamic(_) => {
                    if let Some(dynamic) = inputs.dynamic {
                        totals.absorb(self.encode_dynamic(
                            pass,
                            inputs,
                            dynamic,
                            emission_only,
                            BatchPass::Translucent,
                            Some(run),
                        ));
                    }
                }
                TransparentItem::Character(_) => {
                    let Some(characters) = inputs.characters else {
                        continue;
                    };
                    self.bind_character_state(
                        pass,
                        emission_only,
                        BatchPass::Translucent,
                        inputs.refraction,
                    );
                    for entry in run {
                        if let TransparentItem::Character(selection) = entry.item {
                            totals.absorb(self.encode_character_submeshes(
                                pass,
                                inputs,
                                characters,
                                selection,
                                self.character_pass(inputs.handheld, emission_only),
                                BatchPass::Translucent,
                            ));
                        }
                    }
                }
            }
        }
        totals
    }

    fn transparent_items(
        inputs: WorldEncodeInputs<'_>,
        items: &mut Vec<TransparentEntry>,
        shadow: bool,
    ) {
        items.clear();
        let push = |target: &mut Vec<TransparentEntry>, item, centre| {
            target.push(TransparentEntry {
                item,
                distance: glam::Vec3::from_array(centre).distance_squared(inputs.frame.eye),
                ordinal: target.len(),
            });
        };
        // The shared stable sort already orders every family. Collect each in
        // packed/scene order so ties stay unchanged without sorting subsets.
        for index in inputs
            .geometry
            .pass_indices
            .for_pass(BatchPass::Translucent)
        {
            if let Ok(slot) = usize::try_from(*index)
                && let Some(draw) = inputs.geometry.draws.get(slot)
                && draw.index_count > 0
                && inputs.visible(&draw.bounds, |v| v.world.get(slot))
                && !inputs.capture_plane.is_some_and(|plane| {
                    inputs
                        .materials
                        .slot_for_draw(slot)
                        .and_then(|material| inputs.materials.material_plane(material))
                        == Some(plane)
                })
            {
                push(items, TransparentItem::World(*index), draw.bounds.centre());
            }
        }
        if let Some(props) = inputs.props {
            for (index, draw) in props.draws().iter().enumerate().filter(|(index, draw)| {
                draw.pass == BatchPass::Translucent
                    && draw.index_count > 0
                    && inputs.visible(&draw.bounds, |v| v.props.get(*index))
            }) {
                push(items, TransparentItem::Prop(index), draw.bounds.centre());
            }
        }
        if let Some(dynamic) = inputs.dynamic {
            for index in 0..dynamic.object_count() {
                if (0..dynamic.submesh_count(index)).any(|submesh| {
                    dynamic.submesh_pass(index, submesh) == Some(BatchPass::Translucent)
                }) && let Some(bounds) = dynamic.world_bounds(index)
                    && inputs.visible(&bounds, |v| v.dynamic.get(index))
                {
                    push(items, TransparentItem::Dynamic(index), bounds.centre());
                }
            }
        }
        if let Some(characters) = inputs.characters {
            for index in (0..characters.character_count())
                .filter(|index| characters.has_submesh_pass(*index, BatchPass::Translucent))
            {
                if let Some(bounds) = characters.world_bounds(index)
                    && inputs.visible(&bounds, |v| v.characters.get(index))
                {
                    if shadow {
                        items.push(TransparentEntry {
                            item: TransparentItem::Character(CharacterDraw {
                                character: index,
                                span: None,
                            }),
                            distance: glam::Vec3::from_array(bounds.centre())
                                .distance_squared(inputs.frame.eye),
                            ordinal: items.len(),
                        });
                        continue;
                    }
                    for (span, distance) in characters.transparent_spans(index) {
                        // Keys already describe the posed triangle in this view.
                        items.push(TransparentEntry {
                            item: TransparentItem::Character(CharacterDraw {
                                character: index,
                                span: Some(span),
                            }),
                            distance,
                            ordinal: items.len(),
                        });
                    }
                }
            }
            if !shadow {
                for (character, span, distance) in characters.batch_spans() {
                    items.push(TransparentEntry {
                        item: TransparentItem::Character(CharacterDraw {
                            character,
                            span: Some(span),
                        }),
                        distance,
                        ordinal: items.len(),
                    });
                }
            }
        }
    }

    /// Actual retained CPU ordering capacity for native memory receipts.
    #[cfg(feature = "visual-diagnostics")]
    pub fn transparency_scratch_bytes(&self) -> usize {
        self.transparent_scratch
            .borrow()
            .capacity()
            .saturating_mul(std::mem::size_of::<TransparentEntry>())
    }

    /// Releases map-sized scratch while keeping GPU pipeline objects reusable.
    pub fn release_frame_scratch(&mut self) {
        *self.transparent_scratch.get_mut() = Vec::new();
    }
}
