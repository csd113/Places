//! Character triangle runs must preserve the order of other transparent submissions.
use super::{TransparentEntry, TransparentItem};

/// A handful of ranges uniquely protect draw coalescing across materials,
/// overlapping actors and water/glass. No device or bake; execution is sub-ms.
#[test]
fn character_triangle_runs_do_not_cross_other_transparent_submissions() {
    use super::{CharacterDraw, coalesce_character_triangles};
    use crate::engine::render::wgpu::character_transparency::CharacterSpan;
    let character = |actor, submesh, start| {
        TransparentItem::Character(CharacterDraw {
            character: actor,
            span: Some(CharacterSpan {
                batch: None,
                submesh,
                first_index: start,
                index_count: 3,
            }),
        })
    };
    let mut items: Vec<_> = [
        character(0, 0, 0),
        character(0, 0, 3),
        TransparentItem::World(0),
        character(0, 0, 6),
        character(1, 0, 0),
        character(0, 1, 9),
        character(0, 1, 12),
    ]
    .into_iter()
    .enumerate()
    .map(|(ordinal, item)| TransparentEntry {
        item,
        ordinal,
        distance: 1.0,
    })
    .collect();
    coalesce_character_triangles(&mut items);
    assert_eq!(items.len(), 5, "only two same-state adjacent pairs merge");
    let spans: Vec<_> = items
        .iter()
        .filter_map(|entry| match entry.item {
            TransparentItem::Character(draw) => draw.span.map(|span| {
                (
                    draw.character,
                    span.submesh,
                    span.first_index,
                    span.index_count,
                )
            }),
            TransparentItem::World(_) | TransparentItem::Prop(_) | TransparentItem::Dynamic(_) => {
                None
            }
        })
        .collect();
    assert_eq!(
        spans,
        [(0, 0, 0, 6), (0, 0, 6, 3), (1, 0, 0, 3), (0, 1, 9, 6)],
        "materials, actors and intervening water/glass retain order"
    );
    // A compatible GPU stream stores the actor and emission per vertex. This
    // exception is essential: retaining actor boundaries recreated thousands
    // of tiny draws in the original seven-ghost native reproduction.
    let mut combined: Vec<_> = (0..2)
        .map(|actor| TransparentEntry {
            item: TransparentItem::Character(CharacterDraw {
                character: actor,
                span: Some(CharacterSpan {
                    batch: Some(0),
                    submesh: 0,
                    first_index: u32::try_from(actor).unwrap_or(u32::MAX).saturating_mul(3),
                    index_count: 3,
                }),
            }),
            ordinal: actor,
            distance: 1.0,
        })
        .collect();
    coalesce_character_triangles(&mut combined);
    assert_eq!(
        combined.len(),
        1,
        "adjacent compatible stream triangles merge across actors"
    );
    assert!(
        combined
            .first()
            .and_then(|entry| {
                if let TransparentItem::Character(draw) = entry.item {
                    draw.span
                } else {
                    None
                }
            })
            .is_some_and(|span| span.index_count == 6),
        "the combined range retains both triangles"
    );
}
