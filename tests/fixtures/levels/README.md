# Internal test maps

These authored levels sit outside the playable release roster. Many have
manual or native checks that complement smaller CPU tests. Preserve negative
and boundary controls even when they are not playable.

## Counting

Count Git-tracked JSON documents with `schema: "places-level"`, once per
source path. In `projects/`, use the members declared by each tracked
`places.project.json`. Exclude the release allowlist, bundled menu,
`places-mall`, `underground-mall` and archives. In `tests/fixtures/`, count
level sources recursively in `levels/`, `native/` and `feltling/`, not project
or camera manifests, action scripts, generated packages or untracked content.

This gives **16 levels in 11 dedicated projects and 54 fixture levels**
(43 engine, 10 native, one Feltling). The ten projects in the older inventory
contain 15 levels by these rules. Encounter Lab adds the sixteenth.

## Dedicated projects

| Project | Levels | Distinct check |
| --- | ---: | --- |
| [Celestial Placement](../../../maps/projects/celestial-placement) | 3 | East/west sun and moon direction and shadow controls |
| [Elevator Lab](../../../maps/projects/elevator-lab) | 2 | Physical shaft, stacked landings and in-transit checkpoint rollback |
| [Elevator Links](../../../maps/projects/elevator-links) | 2 | Same-height logical destinations, annex returns, passenger and item custody, door safety and cancellation |
| [Encounter Lab](../../../maps/projects/encounter-lab) | 1 | Two zombie spawn zones, optional companion and death/reset |
| [Janitor Supplies / Maintenance](../../../maps/projects/janitor-supplies) | 2 | Static asset preview and switch, pickup and physics reset controls |
| [Mannequin Appearances](../../../maps/projects/mannequin-appearances) | 1 | Appearance presets across animation, spawning and ragdolls |
| [Mannequin R2 Review](../../../maps/projects/mannequin-r2-review) | 1 | Ordered clips, loop policies, socket offsets and authored handling/locomotion comparisons |
| [Movement Gym](../../../maps/projects/movement-gym) | 1 | Stairs, slopes, steps, acceleration and blocked unduck |
| [Performance Lab](../../../maps/projects/performance-lab) | 1 | Repeatable contact groups, actor/spawn/lifetime load and timing views |
| [Ragdoll Lab](../../../maps/projects/ragdoll-lab) | 1 | Wall/stair/prop contacts, eight-body load, socket release and reset |
| [Shadow Gallery](../../../maps/projects/shadow-only-review) | 1 | Placed and spawned hidden meshes casting shadows, range, mirrors, occlusion and interaction |

## Fixtures

**Engine (43).** Filenames below omit `.json`.

- Movement, collision and recovery — `movement_test`, `level0_pit`,
  `vertical_diagnostic`, `body_contact_native`, `terrain_side_contact_native`,
  `escape_recovery_native`, `editor_trim_contacts`, `test_room`.
- Geometry — `geometry_intentional`, `geometry_broken`,
  `repair/{clean,gap_review,wall_step_x,wall_step_z}`,
  `invalid/geometry_invalid`. The last must fail production source validation.
- Entities, navigation and budgets — `entity_showcase`, `halloween_entities`,
  `prop_showcase`, `prop_stress`, `navigation_layers`, `shared_ai_acceptance`,
  `shared_ai_layers_acceptance`, `capacity_dense`, `capacity_beyond_former_limits`.
  The latter is a CPU-only synthetic-ID/u32 boundary witness.
- Lighting and graphics — `elevator_dark`, `elevator_dark_lit`,
  `elevator_light_screen`, `lighting_contact_walls`, `lighting_diagnostic`,
  `lighting_isolation`, `lighting_quality`, `lighting_repair_cases`,
  `material_transport`, `graphics_fixture_contract`, `rendering_diagnostic`,
  `fog_void_validation`, `round_pool_and_proximity_fade`, `water_transmission`,
  `water_flow`.
- Architecture and assets — `architecture_before`, `architecture_after`,
  `office_asset_review`, `outdoor_kit_showcase`.

**Native (10).** `birthday-light-response.json`, `developer-console.level.json`,
`item-physics.level.json`, `item-surfaces.level.json`, `sound.level.json`,
`sound-stress.level.json` and the [four issue 24 controls](../native/issue24-assets).
The engine fixtures with their own native cameras still count as engine
fixtures, not a second time here.

**Feltling (1).** [Feltling guide fixture](../feltling/levels/feltling_guide.json).

The maintained Home and Pool levels are `maps/projects/environments/levels/home.json`
and `maps/projects/environments/levels/pool.json`.
Obsolete full Hero stage variants and the asset-polish review have been
retired; their surviving contracts are covered by the focused scenes above.
Capture output is ignored.

Compile a positive fixture to isolated state to inspect it:

```sh
mkdir -p /tmp/places-fixture/levels
./target/release/places-map-compiler build tests/fixtures/levels/test_room.json \
  --out /tmp/places-fixture/levels/test_room.placesmap --asset-root assets
PLACES_STATE_ROOT=/tmp/places-fixture PLACES_LEVEL=test_room ./target/release/places
```

`water_flow.json` is the stage 3 manual water example: west still, centre +X
0.8 m/s, east −X 1.6 m/s; matching floating/dense props and bank geometry.
Explicit native authoring/acceptance only; Cargo tests use tiny metadata worlds.
