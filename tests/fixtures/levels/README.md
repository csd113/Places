# Internal test maps

These authored levels sit outside the playable release roster. Many have
manual or native checks. Preserve negative and boundary controls even when
they are not playable.

## Counting

Count Git-tracked JSON documents with `schema: "places-level"`, once per
source path. In `tests/fixtures/`, count level sources recursively in
`levels/`, `native/` and `feltling/`, not project or camera
manifests, action scripts, generated packages or untracked content.
The existing inventory is 54 fixture levels (43 engine, 10 native,
one Feltling).

## Developer playtest projects

Older dedicated projects have been consolidated into the
[pre-0.15.0 historical archive](../../../maps/archive/projects/pre-0.15.0-test-projects.zip).
Do not use them as the default inputs for new feature validation.
Author a fresh current-version project in the native editor instead
([#157](https://github.com/csd113/Places/issues/157)).
The automated fixture sources below remain unchanged.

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
work=$(mktemp -d) || exit 1
mkdir "$work/levels" || exit 1
./target/release/places-editor compile build tests/fixtures/levels/test_room.json \
  --out "$work/levels/test_room.placesmap" --asset-root assets || exit 1
PLACES_STATE_ROOT="$work" PLACES_LEVEL=test_room ./target/release/places
```

`water_flow.json` is the stage 3 manual water example: west still, centre +X
0.8 m/s, east −X 1.6 m/s; matching floating/dense props and bank geometry.
Use it for explicit native authoring and acceptance checks.
