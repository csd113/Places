# Places refactor tree

**Keep one Cargo package, two binaries and four public modules.** The
[renderer](#rendering) is complete. The next step separates the playable
session from the desktop game loop. A crate split can wait until there is
a build or distribution requirement for one.

The original audit covers `0.15.0-dev` at `c6a3582f` ([package manifest](../Cargo.toml)).
The rendering tree shows the implementation based on `3209dbfa`. Other
trees and the [migration order](#migration-order) retain the remaining plan.

[Engine](#engine) · [Rendering](#rendering) · [Game](#game) · [Editor](#editor) · [Map compiler](#map-compiler) · [Migration order](#migration-order)

## Layout at a glance

```text
Places/
├── Cargo.toml, Cargo.lock, rust-toolchain.toml, clippy.toml
├── build.rs                          Compiler identity and Windows resources
├── src/
│   ├── lib.rs                        Four public module roots
│   ├── main.rs                       places → geometry commands or game::run
│   ├── bin/places-editor.rs          places-editor → compile or editor::run
│   ├── engine/
│   │   ├── level/                    LevelDef, authored types and spatial queries
│   │   │   └── schema/               Rooms, doors, actions, props, lights and other records
│   │   ├── project/                  Editable project contract
│   │   ├── package/                  Compiled records, archives and bounded reads
│   │   ├── loader/                   Admission and validation
│   │   ├── assets/, gltf/, materials/, props/
│   │   ├── entities/, ai/, rules/, mechanisms/, scripting/
│   │   ├── collision/, physics/, nav/
│   │   ├── audio/, lighting/         Shared behavior and queries
│   │   ├── render/
│   │   │   ├── facade.rs             Public Renderer
│   │   │   ├── cpu/                  Mesh building, previews and poses
│   │   │   └── wgpu/                 Devices, uploads, pipelines and passes
│   │   │       ├── renderer/         Scene lifetime and frame orchestration
│   │   │       ├── world/            Geometry uploads and draw encoding
│   │   │       └── lighting/         GPU implementation of lighting
│   │   └── runtime/, diagnostics/, tests/
│   ├── game/
│   │   ├── session/                  Shared gameplay for Play and Test Map
│   │   ├── app/                      SDL, load decisions and the frame loop
│   │   │   └── lan/                  Live window and world integration
│   │   ├── multiplayer/              Transport, host decisions and replication
│   │   ├── travel/, persistence/     Member transfers, campaigns and checkpoints
│   │   └── settings/, ui/, console/, bench/, tests/
│   ├── editor/
│   │   ├── document/                 Source, validation, undo and durable saves
│   │   ├── actions/, authoring/, tools/
│   │   ├── ui/, viewport/            Workspace, camera, picking and previews
│   │   ├── playtest/                 Unsaved Test Map and Play Here
│   │   ├── build/, process/          Compiler jobs and external player
│   │   └── safety/, profiling/
│   └── map_compiler/
│       ├── application.rs, job.rs    CLI and shared typed operations
│       ├── build/                    Inputs, world preparation, entries and reuse
│       ├── geometry_check/           Findings, checks and repair commands
│       ├── navigation.rs             Offline bake
│       └── publication.rs, verification.rs, distribution.rs
├── assets/                           Installed assets and catalog
├── maps/                             Authored projects and distribution inventory
├── tests/                            Python checks and maintained fixtures
├── release/                          Packaging, verification and release tests
├── .github/workflows/                CI and release jobs
└── docs/                             Architecture index and subsystem guides
```

The overview groups siblings on one line. The original inventory covered
**847 files in `src/`**, including the [library](../src/lib.rs),
[player](../src/main.rs) and [editor binary](../src/bin/places-editor.rs).
It counted 771 Rust files, 72 WGSL files, the duct metadata, a Python tool
and two SMAA documents. The table compares that inventory with the full plan.
Keep everything outside `src/` at its current path.

| Area | Existing files | Same path | Moved | New files from splits | Target files |
| --- | ---: | ---: | ---: | ---: | ---: |
| Entry points and library | 3 | 3 | 0 | 0 | 3 |
| Engine, excluding rendering | 328 | 325 | 3 | 38 | 366 |
| Rendering | 157 | 97 | 60 | 29 | 186 |
| Game | 113 | 58 | 55 | 28 | 141 |
| Editor | 222 | 130 | 92 | 7 | 229 |
| Map compiler | 24 | 24 | 0 | 15 | 39 |
| **Total** | **847** | **637** | **210** | **117** | **964** |

The renderer now has 185 files, including 28 new Rust modules. The planned
186th file is `render/text.rs` for shared UI measurements in step 2.
The [rendering tree](#rendering) lists only files present today.

## Dependency direction

Read each arrow as “uses.” These are the boundaries to preserve during moves.

```text
game/app          → game/session, game/ui, game/multiplayer, game/persistence
editor/playtest   → game/session, player input, presentation and HUD
editor/build      → map_compiler/job → map_compiler/build → engine
editor/viewport   → engine/render
game/session      → engine
engine/render/wgpu → engine/render/cpu, engine/lighting
```

Keep the engine independent of the three consumers. The binaries choose when
to invoke the compiler. The player frame loop and Test Map can both drive the
same game rules without either one starting the other.

## Where to start

The available Git history is shallow. The counts below use the 67 non-merge
commits touching `src/` in this checkout, including the oldest visible snapshot.
They indicate where edits concentrate, with no claim about runtime performance.

| File at audit | Lines | Commits touching it | First extraction |
| --- | ---: | ---: | --- |
| [wgpu/renderer.rs](../src/engine/render/wgpu/renderer.rs) | 10,655 | 30 | Complete · [GPU admission](../src/engine/render/wgpu/renderer/budget.rs) |
| [wgpu/world.rs](../src/engine/render/wgpu/world.rs) | 5,076 | 21 | Complete · [Uniforms and layouts](../src/engine/render/wgpu/world/bindings.rs) |
| [game/app/mod.rs](../src/game/app/mod.rs#L693) | 7,128 | 16 | `PendingCommit` and installation → `app/load_commit.rs` |
| [map_compiler/mod.rs](../src/map_compiler/mod.rs#L609) | 2,055 | 13 | `required_capabilities` → `build/capabilities.rs` |
| [entities/mod.rs](../src/engine/entities/mod.rs#L938) | 6,785 | 11 | `resolve_world` and component setup → `entities/install.rs` |
| [game/mod.rs](../src/game/mod.rs#L254) | 4,002 | 10 | `CollisionWorld` and `PreparedCollision` → `session/world.rs` |
| [editor/authoring.rs](../src/editor/authoring.rs#L611) | 2,195 | 9 | `Draft` and candidate construction → `authoring/draft.rs` |
| [level/mod.rs](../src/engine/level/mod.rs#L842) | 9,887 | 8 | `ActionDef`, conditions and event bindings → `schema/actions.rs` |

## How to read the trees

- **←** identifies the old path relative to the owner, such as `src/engine/`.
  A directory arrow covers its descendants unless a more specific arrow appears.
- **+** marks a new file for existing logic or a module declaration. The
  rendering tree records completed moves and splits. Elsewhere they are
  proposals. Plain entries keep their names.
- Keep each public entry point stable through explicit Rust re-exports.
  A file such as `world.rs` can own children in `world/`. Use one module root
  per name. Keep the coordinating type in its parent and private methods in child
  modules when they need access to that type's fields.

## Engine

Keep [`LevelDef`](../src/engine/level/mod.rs#L8204) as the single authored
record. Move related definitions and their Serde defaults together, then
re-export them from `level`. Keep [surface queries](../src/engine/level/surfaces.rs),
collision generation and size estimates beside the schema. The loader validates
inputs, the package module owns codecs, and the compiler chooses what to build.

Disambiguate [`entity.rs`](../src/engine/entity.rs) and
[`entities/mod.rs`](../src/engine/entities/mod.rs). Put route playback in
`entities/routes.rs` and neutral pose data such as `DynamicId` and `EntityFrame`
in `scene.rs`. Keep `EntityWorld` as the only owner of handles, event queues and
world state. Preserve the public `engine::entity` path with explicit exports
from an inline compatibility module in `engine/mod.rs`.

<details>
<summary>366 files, with rendering expanded separately</summary>

```text
src/engine/
├── mod.rs
├── ai/
│   ├── mod.rs
│   ├── agent.rs                       + AiAgent, AiState and per-agent memory
│   ├── authoring.rs
│   ├── controller.rs
│   ├── decisions.rs                   + Prey, shelter and destination choices
│   ├── definition.rs                  + AiDef, AiBehavior and validation
│   ├── doors.rs
│   ├── movement.rs
│   ├── perception.rs
│   ├── search.rs
│   ├── senses.rs
│   ├── tasks.rs
│   └── travel.rs
├── assets/
│   ├── mod.rs
│   ├── installed_storage.rs
│   └── reads.rs
├── audio/
│   ├── mod.rs
│   ├── acoustics.rs
│   ├── acoustics/
│   │   ├── openings.rs
│   │   └── rooms.rs
│   ├── catalog.rs
│   ├── dsp.rs
│   ├── hrtf.rs
│   ├── installed.rs
│   ├── native.rs
│   └── wav.rs
├── canonical_json.rs
├── collision/
│   ├── mod.rs
│   ├── index.rs
│   ├── movement.rs
│   └── oriented.rs
├── diagnostics/
│   ├── mod.rs
│   ├── journal.rs
│   ├── logging.rs
│   ├── perf/
│   │   ├── mod.rs
│   │   ├── loading.rs
│   │   ├── platform.rs
│   │   └── workload.rs
│   └── progress.rs
├── entities/
│   ├── mod.rs                         EntityWorld, component stores and the tick entry
│   ├── actions.rs                     + run_action and state changes requested by bindings
│   ├── ai_runtime.rs
│   ├── audio.rs
│   ├── balloon.rs
│   ├── carry.rs
│   ├── checkpoint.rs
│   ├── cinematics.rs
│   ├── commands.rs                    + WorldCommand, DispatchReport and queued results
│   ├── components.rs
│   ├── developer.rs
│   ├── electrical_panels.rs
│   ├── elevators.rs
│   ├── encounter.rs
│   ├── encounter/
│   │   └── zombie_motion.rs
│   ├── environment_flags.rs
│   ├── escalators.rs
│   ├── event_dispatch.rs              Event queue dispatch stays separate from executing actions
│   ├── events.rs
│   ├── feltling/
│   │   ├── mod.rs
│   │   ├── capture.rs
│   │   ├── motion.rs
│   │   ├── policy.rs
│   │   ├── pose.rs
│   │   └── terrain.rs
│   ├── feltlings.rs
│   ├── frames.rs                      + rebuild_entity_frames and dirty output
│   ├── guest_acoustics.rs
│   ├── guest_lifecycle.rs
│   ├── guest_sensing.rs
│   ├── health.rs
│   ├── horde.rs
│   ├── horde/
│   │   └── rewards.rs
│   ├── id.rs
│   ├── install.rs                     + resolve_world, resolve_props and component installation
│   ├── interaction.rs                 + Interactable indexing and target selection
│   ├── lifecycle.rs
│   ├── light_power.rs
│   ├── logic.rs
│   ├── npc_pistol.rs
│   ├── passengers.rs
│   ├── posed_actor_reset.rs
│   ├── ragdoll.rs
│   ├── routes.rs                      ← entity.rs  ·  EntityRoutes and route playback
│   ├── sequence_runtime.rs
│   ├── sequences.rs
│   ├── shared_lights.rs
│   ├── simulation.rs                  + tick_simulation, AI and mechanism scheduling
│   ├── spawn.rs
│   ├── tall_guest/
│   │   ├── mod.rs
│   │   ├── audio_fence.rs
│   │   ├── body_colliders.rs
│   │   ├── capture.rs
│   │   ├── capture/
│   │   │   └── rollback.rs
│   │   ├── checkpoint.rs
│   │   ├── doorway.rs
│   │   ├── foot_contact.rs
│   │   ├── hearing.rs
│   │   ├── lifecycle.rs
│   │   ├── navigation.rs
│   │   ├── prey.rs
│   │   ├── prop_track.rs
│   │   ├── recovery.rs
│   │   └── terrain.rs
│   ├── timers.rs
│   ├── volumes.rs
│   └── volumes/
│       ├── index.rs
│       └── publish.rs
├── gltf/
│   ├── mod.rs
│   ├── accessor.rs
│   ├── animation.rs
│   ├── mesh.rs
│   ├── mesh/
│   │   ├── material.rs
│   │   └── skinning.rs
│   └── parse.rs
├── input.rs
├── interact.rs
├── level/
│   ├── mod.rs                         LevelDef, level defaults and public exports
│   ├── balloon.rs
│   ├── celestial.rs
│   ├── colliders.rs                   + Collision box generation from authored objects
│   ├── construction.rs
│   ├── environment.rs
│   ├── estimates.rs                   + GeometryEstimate and estimate_geometry
│   ├── ground.rs
│   ├── opening_shape.rs
│   ├── runtime_collision.rs           Installed samplers and support queries
│   ├── runtime_collision/
│   │   ├── ceiling.rs                 + WalkableCeiling and overhead clearance
│   │   ├── ladders.rs                 + Ladders and climbing queries
│   │   ├── mesh.rs
│   │   ├── physics.rs
│   │   ├── support.rs
│   │   └── water.rs                   + WaterVolumes and sampling
│   ├── schema/
│   │   ├── mod.rs                     + Private groups for authored definitions and Serde defaults
│   │   ├── actions.rs                 + ActionDef, ConditionDef and EventBindingDef
│   │   ├── atmosphere.rs              + SkyDef, global illumination, fog and void walls
│   │   ├── components.rs              + ComponentDef, CarryDef, fades and triggers
│   │   ├── decals.rs                  + FloorPatchDef, DecalDef and projection
│   │   ├── doors.rs                   + DoorDef, DoorFrame and door materials
│   │   ├── flights.rs                 + RampDef, StairDef, LadderDef and pitch helpers
│   │   ├── lights.rs                  + LightFixtureDef, LightDef and emission records
│   │   ├── presentation.rs            + VisualStyleLock, TextureFilteringLock and PresentationLocks
│   │   ├── props.rs                   + PropDef, spans, animation and prop lights
│   │   ├── rooms.rs                   + RoomDef, CeilingProfileDef and FloorRegionDef
│   │   ├── routes.rs                  + EntityRouteDef and RouteStepDef
│   │   ├── structures.rs              + Columns, pillars, archways, guardrails and trim records
│   │   ├── walls.rs                   + WallDef, WallOpeningDef, half walls and arcs
│   │   └── water.rs                   + WaterVolumeDef and CausticsDef
│   ├── structure.rs
│   ├── surfaces.rs
│   ├── surfaces/
│   │   ├── segment.rs
│   │   └── segment/
│   │       ├── budget.rs
│   │       └── lowered.rs
│   ├── tessellation.rs
│   ├── trim.rs
│   ├── trim/
│   │   └── carrier.rs
│   ├── wall_segment.rs
│   ├── wall_slices.rs                 + Resolved openings and wall_solid_slices
│   ├── water_motion.rs
│   ├── zombie_horde.rs
│   └── zombie_horde/
│       ├── boards.rs
│       ├── mounts.rs
│       ├── routing.rs
│       └── traversal.rs
├── lighting/                          Light and visibility rules, plus reusable WGSL
│   ├── mod.rs
│   ├── attached_light_visibility.wgsl
│   ├── attached_lights.rs
│   ├── cabin.wgsl
│   ├── caustics.wgsl
│   ├── caustics_controls.rs
│   ├── character_cavity.rs
│   ├── clusters.rs
│   ├── color.rs
│   ├── directional.rs
│   ├── elevator.rs
│   ├── entity_light.wgsl
│   ├── entity_probes.wgsl
│   ├── entity_shadows.wgsl
│   ├── flashlight.rs
│   ├── flashlight_caster.wgsl
│   ├── flashlight_visibility.wgsl
│   ├── indirect.rs
│   ├── light.rs
│   ├── math.rs
│   ├── placement.rs
│   ├── posed_directions.wgsl
│   ├── posed_topology.rs
│   ├── posed_traversal.wgsl
│   ├── posed_visibility.rs
│   ├── probe_grid.wgsl
│   ├── probe_paths.wgsl
│   ├── probe_radiance.wgsl
│   ├── probe_sampling.wgsl
│   ├── probe_update.wgsl
│   ├── reflection_probe.rs
│   ├── reflections.rs
│   ├── reflections/
│   │   ├── filter.wgsl
│   │   ├── refresh.rs
│   │   └── sampling.wgsl
│   ├── screen.rs
│   ├── screen.wgsl
│   ├── shadows.rs
│   ├── sources.rs
│   ├── sources/
│   │   ├── focus.rs
│   │   └── moving.rs
│   ├── tracing.wgsl
│   ├── tracing_scene.wgsl
│   ├── transport.rs
│   ├── transport/
│   │   ├── alpha.rs
│   │   ├── bvh.rs
│   │   ├── tracing.rs
│   │   └── tracing/
│   │       └── bodies.rs
│   ├── transport_surfaces.rs
│   ├── tuning.rs
│   ├── water_optics.wgsl
│   ├── world_diffuse.wgsl
│   ├── world_emission.wgsl
│   ├── world_reflection_weight.wgsl
│   └── world_ultraviolet.wgsl
├── loader/                            Admission, installed maps and level validation
│   ├── mod.rs
│   ├── manager.rs
│   ├── map_zip.rs
│   └── validation/
│       ├── mod.rs
│       ├── entities.rs
│       ├── entities/
│       │   ├── actions.rs             + Action validation and target rules
│       │   ├── bindings.rs            + Binding targets and conditions
│       │   ├── components.rs          + Component values and carry eligibility
│       │   ├── sequences.rs           + Timers, sequences and zero-delay cycles
│       │   └── volumes.rs             + Occupancy and item filters
│       ├── environment.rs
│       ├── geometry.rs
│       ├── lighting.rs
│       ├── motion.rs
│       └── props.rs
├── materials/
│   ├── mod.rs
│   ├── builtin.rs
│   ├── color.rs
│   ├── decal.rs
│   ├── emission.rs
│   ├── fixture_sheets.rs
│   ├── fluorescence.rs
│   ├── ground.rs
│   ├── image.rs
│   ├── model_keys.rs
│   ├── pack.rs
│   ├── reflection.rs
│   ├── resolve.rs
│   └── response.rs
├── mechanisms/
│   ├── mod.rs
│   ├── animated_door.rs
│   ├── door.rs
│   ├── electrical_panel.rs
│   ├── elevator.rs
│   ├── escalator.rs
│   ├── escalator/
│   │   └── rig.rs
│   └── shutter.rs
├── nav/
│   ├── mod.rs
│   └── query.rs
├── package/                           Record types, codecs and bounded archive access
│   ├── mod.rs
│   ├── archive.rs
│   ├── archive/
│   │   ├── bounded_zstd.rs
│   │   ├── compressed.rs
│   │   ├── ordinary_snapshot.rs
│   │   ├── read_trace.rs
│   │   ├── receive.rs
│   │   ├── receive_windows.rs
│   │   ├── staging.rs
│   │   └── staging/
│   │       └── files.rs
│   ├── binary.rs
│   ├── catalog_inputs.rs
│   ├── collision.rs
│   ├── collision/
│   │   └── segments.rs
│   ├── dependencies.rs
│   ├── hash.rs
│   ├── manifest.rs
│   ├── mesh.rs
│   ├── navigation.rs
│   ├── project.rs
│   ├── project/
│   │   └── snapshot.rs
│   ├── props.rs
│   ├── release.rs
│   ├── semantics.rs
│   ├── shared_props.rs
│   ├── shared_props/
│   │   └── staging.rs
│   ├── world.rs
│   └── world/
│       ├── prepared.rs
│       └── windows_identity.rs
├── paths.rs                           Checkout discovery and installed paths
├── physics/
│   ├── mod.rs
│   ├── activation.rs
│   ├── collision.rs
│   ├── config.rs
│   ├── contact_solver.rs
│   ├── contacts.rs
│   ├── hold.rs
│   ├── impacts.rs
│   ├── ragdoll.rs
│   ├── ragdoll/
│   │   └── profile.rs                 ← physics/ragdoll_profile.rs
│   ├── recovery.rs
│   ├── surfaces.rs
│   ├── trigger_path.rs
│   ├── water.rs
│   ├── world.rs                       ItemWorld owns the live solver and bodies
│   └── world/
│       ├── admission.rs               + Body initialization and spawn_with_admission
│       ├── checkpoint.rs              ← physics/checkpoint.rs
│       ├── mounted.rs
│       ├── prop_fracture.rs
│       ├── prop_fracture/
│       │   ├── bottle_contacts.rs
│       │   └── bottles.rs
│       ├── reset.rs                   + Group reset, destination checks and layout restore
│       ├── shared.rs
│       ├── snapshot.rs
│       └── step.rs                    + Fixed stepping, door updates and contacts
├── project/
│   ├── mod.rs
│   ├── assets.rs
│   ├── flicker.rs
│   ├── folder.rs
│   ├── json.rs
│   ├── links.rs
│   ├── metadata.rs
│   ├── path.rs
│   └── source.rs
├── props/
│   ├── mod.rs
│   ├── catalog.rs
│   ├── extractor_hood.rs
│   ├── feltling_carry.rs
│   ├── feltling_costume.rs
│   ├── humanoid_motion.rs
│   └── model_collision.rs
├── quality.rs
├── render/                            expanded in the rendering tree
├── rules/
│   ├── mod.rs
│   ├── game_mode.rs
│   ├── game_mode/
│   │   ├── hunt.rs
│   │   └── hunt/
│   │       └── starts.rs
│   ├── health.rs
│   ├── pickup_catalog.rs
│   ├── pistol.rs
│   ├── prop_hunt.rs
│   ├── prop_hunt/
│   │   ├── clearance.rs
│   │   ├── eligibility.rs
│   │   ├── routes.rs
│   │   └── sight.rs
│   ├── representation.rs
│   └── tools.rs
├── runtime/
│   ├── mod.rs
│   ├── resources.rs
│   └── work.rs
├── scene.rs                           DynamicId, EntityFrame, poses and hands
├── scripting/
│   ├── mod.rs
│   ├── api.rs
│   ├── campaign.rs
│   ├── checkpoint.rs
│   ├── standard.rs
│   └── task_value.rs
├── spatial.rs
└── tests/                             Keep existing private test registrations
    ├── pool_coverage.rs
    ├── pose_chain.rs
    ├── posed_seams.rs
    ├── probe_reuse.rs
    ├── reservation_pressure.rs
    ├── rigid_shadows.rs
    ├── shadow_occlusion.rs
    ├── shadow_residency.rs
    ├── steering_sweep.rs
    ├── support_window.rs
    └── transport_rays.rs
```

</details>

## Rendering

**Complete.** The [facade](../src/engine/render/facade.rs) still exposes
`Renderer`. The compiler and editor share [CPU level preparation](../src/engine/render/cpu/level_build.rs)
without creating a device. [Wall layout](../src/engine/render/cpu/geometry/walls.rs)
owns joins and material runs. Its private [emitter](../src/engine/render/cpu/geometry/walls/emit.rs)
uses that layout for faces, reveals and caps. Character state stays with
[`Character` and `CharacterAnimator`](../src/engine/render/cpu/character.rs).

[`WgpuRenderer`](../src/engine/render/wgpu/renderer.rs) owns resources and
coordinates frames. [Admission](../src/engine/render/wgpu/renderer/budget.rs)
counts both worlds. [Uploads](../src/engine/render/wgpu/renderer/upload.rs)
advance the candidate until the [single commit](../src/engine/render/wgpu/renderer/install.rs).
Failure or cancellation leaves the displayed world in place.
[`WorldPipeline`](../src/engine/render/wgpu/world.rs) owns the encoding
interface. Its [pipeline builder](../src/engine/render/wgpu/world/pipelines.rs)
assembles the shaders in order. Shared policy stays in `engine/lighting`.
GPU allocations, dispatch and bindings stay in `render/wgpu/lighting`.
See [renderer ownership](ENGINE.md#renderer-ownership).

<details>
<summary>185 files under engine/render</summary>

```text
src/engine/render/
├── mod.rs
├── cpu/                               ← render/common/
│   ├── mod.rs                         CPU types, shared constants and exports
│   ├── animation.rs
│   ├── atmosphere.rs
│   ├── blood.rs
│   ├── camera.rs
│   ├── canonical_props.rs
│   ├── character.rs                   Character, animator state and public pose API
│   ├── character/
│   │   ├── clips.rs                   + ClipPlayer, channel sampling and morphs
│   │   ├── cues.rs                    + Playback cues, gestures and gaze
│   │   ├── hands.rs
│   │   ├── hands/
│   │   │   ├── arm.rs
│   │   │   ├── authored.rs
│   │   │   └── targets.rs
│   │   ├── pose.rs                    + Pose evaluation, joint palettes and skinning
│   │   ├── rig.rs                     + Rig, local transforms and joint classification
│   │   └── scene.rs                   + Placement claims, spawning and frame updates
│   ├── doors.rs
│   ├── dynamic.rs
│   ├── dynamic/
│   │   └── grip.rs
│   ├── dynamic_visibility.rs
│   ├── effects.rs
│   ├── electrical_panels.rs
│   ├── elevators.rs
│   ├── framebuffer.rs
│   ├── geometry.rs                    Shared context and static emission order
│   ├── geometry/
│   │   ├── architecture.rs            ← render/common/architecture.rs
│   │   ├── architecture/
│   │   │   ├── curves.rs              + Arc walls and pillars
│   │   │   ├── flights.rs             + Ramp and stair faces
│   │   │   ├── passages.rs            + Arched passages and vault profiles
│   │   │   └── trim.rs                + Rails, thresholds and baseboards
│   │   ├── contact.rs                 ← render/common/contact.rs
│   │   ├── decals.rs                  ← render/common/decals.rs
│   │   ├── fixtures.rs                ← render/common/fixtures.rs
│   │   ├── floors.rs                  + Floor and ceiling grids, merging and skirts
│   │   ├── segment.rs
│   │   ├── structure.rs               ← render/common/structure.rs
│   │   ├── walls.rs                   + WallLayout, material runs and joins
│   │   ├── walls/
│   │   │   └── emit.rs                + Wall faces, reveals and caps
│   │   └── water.rs                   ← render/common/water.rs
│   ├── globe_snow.rs
│   ├── level_build.rs                 One geometry builder for compilation and live previews
│   ├── light_transport.rs
│   ├── materials.rs
│   ├── mesh.rs
│   ├── normal.rs
│   ├── occlusion.rs
│   ├── posed_normals.rs
│   ├── postprocess.rs
│   ├── preview_cache.rs
│   ├── prop_vertices.rs
│   ├── props.rs
│   ├── reflections.rs
│   ├── snow.rs
│   ├── stats.rs
│   ├── storm.rs
│   └── view.rs
├── facade.rs                          Renderer API for the game and editor
├── font.rs
├── weather.rs
└── wgpu/
    ├── mod.rs
    ├── atmosphere.wgsl
    ├── attached_lights.wgsl
    ├── caustics.rs
    ├── caustics.wgsl
    ├── character.rs
    ├── character/
    │   ├── arms.rs                    ← render/wgpu/character_arms.rs
    │   ├── audit.rs                   ← render/wgpu/character_audit.rs
    │   ├── blend.rs                   ← render/wgpu/character_blend.rs
    │   └── transparency.rs            ← render/wgpu/character_transparency.rs
    ├── compute.rs
    ├── decals.rs
    ├── decals/
    │   └── staged.rs
    ├── decals.wgsl
    ├── diagnostics.rs
    ├── diagnostics.wgsl
    ├── dynamic.rs
    ├── effects.rs
    ├── effects.wgsl
    ├── environment.rs
    ├── flashlight.rs
    ├── gpu_timing.rs
    ├── lighting/                      GPU buffers, dispatch, receivers and shader bindings
    │   ├── mod.rs
    │   ├── body_buffers.wgsl
    │   ├── clusters.rs
    │   ├── clusters.wgsl
    │   ├── direct.wgsl
    │   ├── emitter.wgsl
    │   ├── entities.rs
    │   ├── entities/
    │   │   ├── proxy.rs
    │   │   ├── receivers.rs
    │   │   └── rigid.rs
    │   ├── indirect.wgsl
    │   ├── lights.wgsl
    │   ├── plan.rs                    GPU lighting plan
    │   ├── probe_bindings.wgsl
    │   ├── probes.rs
    │   ├── publish.wgsl
    │   ├── ray_buffers.wgsl
    │   ├── receiver_history.rs
    │   ├── receiver_lookup.wgsl
    │   ├── receiver_queue.wgsl
    │   ├── receiver_refine.wgsl
    │   ├── receiver_refresh.wgsl
    │   ├── receiver_support.wgsl
    │   ├── receiver_visibility.wgsl
    │   ├── receivers.rs
    │   ├── records.rs
    │   ├── scroll.wgsl
    │   ├── shadow_blockers.wgsl
    │   ├── shadow_classify.wgsl
    │   ├── shadow_memo.wgsl
    │   ├── shadows.rs
    │   └── world_grid.wgsl
    ├── lighting_visibility.rs
    ├── material.rs
    ├── menu.wgsl
    ├── pool_visibility.rs
    ├── pool_visibility.wgsl
    ├── posed_ambient.rs
    ├── posed_ambient.wgsl
    ├── posed_topology.rs
    ├── posed_visibility.rs
    ├── posed_visibility_layout.wgsl
    ├── post.wgsl
    ├── postprocess.rs
    ├── postprocess/
    │   ├── bloom_probe.rs             ← render/wgpu/bloom_probe.rs
    │   ├── probe.rs                   ← render/wgpu/postprocess_probe.rs
    │   ├── smaa.rs                    ← render/wgpu/smaa.rs
    │   └── smaa/                      ← render/wgpu/smaa/
    │       ├── LICENSE.md
    │       ├── SOURCE.md
    │       ├── blend.wgsl
    │       ├── edges-luma.wgsl
    │       └── weights.wgsl
    ├── prop_instances.rs
    ├── prop_instances.wgsl
    ├── props.rs
    ├── props/
    │   └── staged.rs
    ├── readback.rs
    ├── reflections.rs
    ├── reflections/
    │   └── filter.rs
    ├── refraction.rs
    ├── refraction.wgsl
    ├── renderer.rs                    WgpuRenderer and the order of work in render_scene
    ├── renderer/
    │   ├── budget.rs                  + MapGpuPlan, resource charges and admission
    │   ├── captures.rs                + Reflection views and capture scheduling
    │   ├── device.rs                  + Device creation, surface lifecycle and resize
    │   ├── diagnostics.rs             + Readback requests, timing and resource traces
    │   ├── dynamic.rs                 + Live transforms and moving geometry publication
    │   ├── install.rs                 + PreparedInstall, cancellation and the sole commit point
    │   ├── menu.rs                    ← render/wgpu/menu.rs
    │   ├── passes.rs                  + Opaque, overlay, refraction and post passes
    │   ├── runtime_models.rs          + Runtime model handles, placement and retirement
    │   ├── scene_lighting.rs          ← render/wgpu/scene_lighting.rs
    │   ├── startup.rs                 ← render/wgpu/startup.rs
    │   ├── tool_view.rs               ← render/wgpu/tool_view.rs
    │   └── upload.rs                  + UploadPhase, staged transfers and polling
    ├── screen.rs
    ├── skinning.rs
    ├── skinning.wgsl
    ├── sky.rs
    ├── sky/
    │   └── loading.rs
    ├── sky.wgsl
    ├── storm.wgsl
    ├── surface.rs
    ├── texture.rs
    ├── texture/
    │   └── worker.rs
    ├── ui.rs
    ├── ui.wgsl
    ├── water.rs
    ├── water.wgsl
    ├── water_surface_nodes.wgsl
    ├── world.rs                       WorldPipeline and its public encoding interface
    ├── world/
    │   ├── bindings.rs                + Uniforms, layouts and binding construction
    │   ├── draw.rs                    + Dynamic, character, prop and static draws
    │   ├── geometry.rs                + WorldChunk, WorldUpload and WgpuWorldGeometry
    │   ├── pipelines.rs               + Shader variants and pipeline creation
    │   ├── textures.rs                + WorldTextures and resolution
    │   ├── transparency.rs            + Transparent item ordering and encoding
    │   └── visibility.rs              + ViewVisibility and visible instances
    ├── world.wgsl
    ├── world_fragment.wgsl
    ├── world_material.wgsl
    ├── world_reflection_capture.wgsl
    └── world_shaded.wgsl
```

</details>

## Game

Give `Game` and `CollisionWorld` a home in `game/session`. The native
[`FrameLoop`](../src/game/app/mod.rs#L764) and editor
[Test Map](../src/editor/test_session.rs) each drive a session. Keep the
shared input, effective presentation and HUD functions accessible to both.
Session code should have no imports from `game::app`, the editor or LAN transport.

| Current dependency | Proposed change |
| --- | --- |
| [Test Map carry](../src/editor/test_session/npc_carry.rs#L12) imports [game loop helpers](../src/game/app/carry_runtime.rs#L43) | Put placement, grip alignment, contact timing and reset records in `session/carry.rs`. Keep replica delivery and `FrameLoop` methods in the app. |
| [Checkpoint snapshots](../src/game/checkpoint.rs#L238) store [an app-owned ledger](../src/game/app/elevator_cargo.rs#L18) | Move the serializable ledger and resident data to `travel/cargo.rs`. Preserve field names, defaults and validation. Keep live item access in the app. |
| [Presence draws chat](../src/game/multiplayer/presence.rs#L163) while [UI imports lobby state](../src/game/ui.rs#L13) | Let `ui/presence.rs` read a small view of peer state. Keep message ownership, delivery and avatar sync in multiplayer. |
| [Settings](../src/game/settings.rs#L28) read LAN names and key reservations | Put name validation and bindings in `settings/`. Retain one shared definition for the protocol and UI. |
| [Horde](../src/game/zombie_horde.rs#L29) combines local play, network limits and HUD drawing | Leave boards and repair in the session. Move network checks to `multiplayer/horde.rs` and rendering to `ui/horde.rs`. |

<details>
<summary>141 files under game</summary>

```text
src/game/
├── mod.rs                             game::run and stable game exports
├── app/
│   ├── mod.rs                         FrameLoop, run and top-level frame scheduling
│   ├── actions.rs                     Native acceptance actions
│   ├── audio_runtime.rs
│   ├── audio_runtime/
│   │   └── guest_delivery.rs
│   ├── authoring_trace.rs
│   ├── auto_quality.rs
│   ├── carry_runtime.rs               Live ownership, FrameLoop hooks and replica delivery
│   ├── checkpoints.rs
│   ├── commands.rs                    + Interaction dispatch and apply_world_commands
│   ├── console_input.rs
│   ├── diagnostics.rs                 + Scripted actions, snapshots and benchmark hooks
│   ├── elevator_cargo.rs              Capture and apply live item transfers
│   ├── elevator_runtime.rs
│   ├── events.rs                      + handle_event and input routing
│   ├── flashlight.rs                  FrameLoop controls and scripted view
│   ├── hands.rs
│   ├── item_input.rs
│   ├── item_runtime.rs
│   ├── lan/                           Window and active-world hooks
│   │   ├── mod.rs                     ← app/multiplayer.rs
│   │   ├── horde.rs                   ← app/local_horde.rs
│   │   ├── join.rs                    ← app/local_join.rs
│   │   ├── lobby.rs                   ← app/local_lobby.rs
│   │   ├── play.rs                    ← app/local_play.rs
│   │   ├── prop_hunt.rs               ← app/local_prop_hunt.rs
│   │   ├── prop_hunt/                 ← app/local_prop_hunt/
│   │   │   ├── authority.rs
│   │   │   ├── hud.rs
│   │   │   └── presentation.rs
│   │   └── world.rs                   ← app/local_world.rs
│   ├── load_commit.rs                 + PendingCommit, advance_loading and install_loaded_world
│   ├── loading.rs                     CPU worker, cancellation and prepared worlds
│   ├── mannequin_bowling.rs
│   ├── map_import.rs
│   ├── menu.rs                        + Menu navigation, pointer handling and menu images
│   ├── present.rs                     + Camera selection, HUD submission and presentation
│   ├── ragdoll_runtime.rs
│   ├── startup.rs
│   ├── tools.rs
│   ├── video.rs
│   └── window.rs                      + SDL window creation and display confirmation
├── bench.rs
├── bench/
│   └── lighting_sequence.rs
├── console/
│   ├── mod.rs
│   ├── command.rs
│   ├── runtime.rs
│   └── ui.rs
├── display.rs
├── input.rs                           Event translation and InputState for both play contexts
├── locomotion.rs                      ← portal_movement.rs  ·  Stateless motion and default WALK_SPEED
├── movement_probe.rs
├── multiplayer/                       LAN protocol, membership, replication and host decisions
│   ├── mod.rs
│   ├── computer_name.rs
│   ├── discovery.rs
│   ├── horde.rs                       Host projection and LAN capacity checks
│   ├── lobby.rs
│   ├── package.rs
│   ├── play.rs
│   ├── presence.rs                    Peer state and avatar synchronization
│   ├── prop_hunt.rs
│   ├── prop_hunt/
│   │   ├── display.rs
│   │   └── host.rs
│   ├── protocol.rs
│   ├── scene.rs
│   ├── session.rs
│   ├── session/
│   │   ├── active.rs                  ← multiplayer/active.rs
│   │   └── lobby.rs                   ← multiplayer/lobby_session.rs
│   ├── shared_world.rs
│   ├── sight.rs
│   ├── transport.rs
│   └── wave.rs
├── persistence/
│   ├── mod.rs                         + Campaign and checkpoint entry points
│   ├── campaign.rs                    ← campaign.rs
│   ├── campaign/                      ← campaign/
│   │   ├── receipt.rs
│   │   └── writer.rs
│   ├── checkpoint.rs                  ← checkpoint.rs
│   └── save.rs                        ← save.rs
├── presentation.rs
├── session/
│   ├── mod.rs                         + Game, AppState and the playable session tick
│   ├── actions.rs                     ← gameplay_actions.rs
│   ├── audio.rs                       ← audio.rs  ·  WorldAudio for the player and Test Map
│   ├── audio/                         ← audio/
│   │   ├── christmas.rs               Playback only
│   │   └── handling.rs
│   ├── carry.rs                       + CarryPlacement, ContactMotion, GripAlignment and OwnedItemReset
│   ├── companion_tool.rs              ← companion_tool.rs
│   ├── developer.rs                   ← developer.rs
│   ├── flashlight.rs                  + Shared attachment update, including Test Map
│   ├── health.rs                      ← health.rs
│   ├── movement.rs                    + Stance, movement constraints and step order
│   ├── movement/
│   │   ├── horizontal.rs              + Horizontal sweep and step resolution
│   │   ├── ladder.rs                  + Ladder attachment and climbing
│   │   ├── support.rs                 + Surface selection and walkable support
│   │   ├── vertical.rs                + Gravity, landing and ceiling contact
│   │   └── water.rs                   ← water.rs
│   ├── pistol.rs                      ← pistol.rs
│   ├── player_items.rs                ← player_items.rs
│   ├── player_model.rs                ← player_model.rs  ·  Local mannequin and hand state
│   ├── player_model/                  ← player_model/
│   │   ├── gesture.rs
│   │   ├── hands.rs
│   │   ├── ladder.rs
│   │   └── world_tool.rs
│   ├── player_shape.rs                ← player_shape.rs
│   ├── prop_hunt.rs                   ← prop_hunt.rs
│   ├── prop_hunt/                     ← prop_hunt/
│   │   ├── aim.rs
│   │   ├── avatars.rs
│   │   └── fit.rs
│   ├── recovery.rs                    ← recovery.rs
│   ├── representation.rs              ← representation.rs
│   ├── representation_camera.rs       ← representation_camera.rs
│   ├── runtime.rs                     ← gameplay_runtime.rs
│   ├── spawn.rs                       ← play_spawn.rs  ·  Pose, spawn_position and installed spawn checks
│   ├── tools.rs                       ← tools.rs
│   ├── trigger_trace.rs               ← trigger_trace.rs
│   ├── world.rs                       + CollisionWorld, PreparedCollision and world installation
│   └── zombie_horde.rs                ← zombie_horde.rs  ·  Barricades, repair and local purchases
├── settings.rs
├── settings/
│   ├── bindings.rs                    + KeyBindings, reserved chat key and conflict checks
│   ├── player_colour.rs               ← player_colour.rs
│   └── player_name.rs                 + PlayerName and display_character from multiplayer/mod.rs
├── tests/                             Keep campaign_writes registered from campaign.rs
│   └── campaign_writes.rs
├── travel/
│   ├── mod.rs                         + Member travel and arrival rules
│   ├── cargo.rs                       + Ledger, serialized residents and transferred item data
│   └── elevator.rs                    ← elevator_transport.rs
├── ui.rs                              UiState, drawing primitives and geometry cache
└── ui/
    ├── health.rs
    ├── horde.rs                       + Round display and repair outlines
    ├── hud.rs                         + Crosshair, guidance, prompts and shared HUD labels
    ├── menu.rs                        Page selection and menu intents
    ├── menu/
    │   ├── draw.rs                    + Rows, cards, descriptions and modal rendering
    │   ├── lan.rs                     ← ui/lan.rs  ·  Lobby and join screens
    │   ├── layout.rs                  + Page layout and hit targets
    │   └── navigation.rs              + Selection, pointer state and scrolling
    ├── menu_background.rs             ← menu_background.rs
    ├── menu_background/               ← menu_background/
    │   ├── decode.rs
    │   ├── decode/
    │   │   └── container.rs
    │   └── playback.rs
    ├── perf_overlay.rs                ← perf_overlay.rs
    ├── pointer.rs
    ├── presence.rs                    + draw_chat, draw_roster and draw_name
    ├── settings.rs                    + Settings rows, actions and value adjustments
    ├── subtitles.rs
    └── world_labels.rs                ← world_labels.rs
```

</details>

## Editor

Keep the [document](../src/editor/document.rs) authoritative. A tool drafts
an edit, an action routes it, and the document validates and records one
undoable change. A viewport preview or Test Map session reads a private
snapshot. The [viewport handoff](../src/editor/viewport/test_runtime.rs)
stays beside the renderer. The [test preparation worker](../src/editor/test_prepare.rs)
and disposable session move together into `playtest/`. Playtest code and
[verification](../src/editor/verification.rs) are production features.

Today 23 editor files contain `crate::game` references. Some are intentional.
Keep the player pose, movement limits and gameplay adapters shared. Move
[font measurement and fitting](../src/game/ui.rs#L793) into
`engine/render/text.rs` for both UIs. Move the
[music box placement preset](../src/game/audio/christmas.rs#L15) to
`document/physics_placement.rs`, beside the [eligibility check](../src/editor/document/physics_placement.rs#L46).
Its [other caller](../src/editor/document/objects.rs#L1076) is also an editor
document operation. Keep audio playback in the game.

<details>
<summary>229 files under editor</summary>

```text
src/editor/
├── mod.rs                             App, editor::run and lifecycle coordination
├── actions.rs                         Route Action to an owner and apply the result
├── actions/
│   ├── assets.rs                      ← asset_actions.rs
│   ├── components.rs                  ← component_actions.rs
│   ├── fields.rs                      + Field labels, editing and apply_field
│   ├── gameplay.rs                    ← gameplay_actions.rs
│   ├── geometry.rs                    ← geometry_actions.rs
│   ├── modal.rs                       + Pending, Popup and modal input
│   └── safety.rs                      ← safety_actions.rs
├── audio_preview.rs
├── authoring.rs                       Tool and Command for record forms
├── authoring/
│   ├── apply.rs                       + Apply, delete and admission to one document edit
│   ├── circulation.rs
│   ├── creatures.rs
│   ├── decks.rs
│   ├── details.rs
│   ├── draft.rs                       + Draft, candidate construction and field initialization
│   ├── elevators.rs
│   ├── fields.rs
│   ├── frosting.rs
│   ├── generators.rs
│   ├── routes.rs
│   ├── sheets.rs
│   ├── walls.rs
│   └── wiring.rs
├── browser.rs
├── build/
│   ├── mod.rs                         + Build requests, finish_build and publication results
│   ├── feedback.rs                    ← operation_feedback.rs
│   ├── feedback/                      ← operation_feedback/
│   │   └── error_log.rs
│   ├── package_session.rs             ← package_session.rs
│   ├── package_session/               ← package_session/
│   │   └── cleanup.rs
│   └── status.rs                      ← build_status.rs
├── document.rs                        Raw source, validated view, revision and history
├── document/
│   ├── behavior.rs
│   ├── cinematics.rs
│   ├── circuits.rs
│   ├── commands.rs                    Single undo boundary for compound edits
│   ├── components.rs
│   ├── components/
│   │   ├── bindings.rs
│   │   ├── capabilities.rs
│   │   ├── identity.rs
│   │   ├── identity/
│   │   │   └── slots.rs
│   │   └── values.rs
│   ├── dragging.rs
│   ├── flicker.rs
│   ├── fog.rs
│   ├── game_modes.rs
│   ├── gameplay.rs
│   ├── gameplay/
│   │   ├── behavior.rs
│   │   ├── checkpoints.rs
│   │   ├── properties.rs
│   │   ├── shadow_only.rs
│   │   ├── spawn_zones.rs
│   │   └── triggers.rs
│   ├── geometry.rs
│   ├── history.rs
│   ├── identity.rs
│   ├── intent.rs
│   ├── local_floor.rs
│   ├── member_publication.rs
│   ├── mounting.rs
│   ├── objects.rs
│   ├── persistence.rs
│   ├── physics_placement.rs           Own the music_box_preset used by both document edits
│   ├── project.rs
│   ├── prop_hunt.rs
│   ├── references.rs
│   ├── room_resize.rs
│   ├── room_resize/
│   │   └── eaves.rs
│   ├── save.rs
│   ├── save/                          Save journal and recovery
│   │   ├── staged.rs
│   │   └── staged/
│   │       ├── journal.rs
│   │       └── recovery.rs
│   ├── scripts.rs
│   ├── scripts/
│   │   └── scope.rs
│   ├── signs.rs
│   ├── source.rs
│   ├── templates.rs
│   ├── wall_edit.rs
│   ├── wall_edit/                     Validated wall edits shared by pointer and numeric tools
│   │   ├── perimeter.rs
│   │   ├── segment.rs
│   │   ├── snap.rs
│   │   └── support.rs
│   └── zombie_horde.rs
├── focus.rs
├── input.rs
├── performance.rs
├── playtest/
│   ├── mod.rs                         + Test preparation and session entry points
│   ├── play_here.rs                   ← play_here.rs
│   ├── prepare.rs                     ← test_prepare.rs  ·  Unsaved snapshots, navigation and PreparedTest
│   ├── session.rs                     ← test_session.rs  ·  Private inputs and world lifetime
│   └── session/                       ← test_session/
│       ├── commands.rs
│       ├── npc_carry.rs
│       ├── physics.rs
│       ├── speech.rs
│       └── tools.rs
├── process.rs                         Compiler worker and external player lifetime
├── process/
│   ├── child.rs
│   ├── containment_unix.rs
│   ├── containment_unsupported.rs
│   └── containment_windows.rs
├── profiling.rs
├── profiling/
│   └── document_session.rs
├── projects.rs                        Editable project and member controls
├── projects/
│   └── members.rs
├── safety.rs
├── safety/
│   ├── boundaries.rs
│   ├── corrections.rs
│   ├── integrity.rs
│   ├── items.rs
│   ├── job.rs
│   ├── models.rs
│   ├── models/
│   │   └── candidates.rs
│   └── navigation.rs                  ← navigation.rs  ·  Navigation inspection via compiler preparation
├── selection.rs
├── tools/
│   ├── mod.rs                         + Interactive tool controllers and transient drafts
│   ├── behavior.rs                    ← behavior.rs
│   ├── behavior/                      ← behavior/
│   │   ├── model.rs
│   │   ├── parameters.rs
│   │   └── sheet.rs
│   ├── cinematics.rs                  ← cinematics.rs
│   ├── cinematics/                    ← cinematics/
│   │   ├── fields.rs
│   │   └── sheet.rs
│   ├── construction.rs                ← construction.rs
│   ├── construction/
│   │   └── wall_drag.rs               ← wall_drag.rs
│   ├── duct_join_metadata.json        ← duct_join_metadata.json
│   ├── ducts.rs                       ← ducts.rs
│   ├── electrical_panel.rs            ← electrical_panel.rs
│   ├── elevators.rs                   ← elevators.rs
│   ├── elevators/                     ← elevators/
│   │   ├── embedding.rs
│   │   ├── links.rs
│   │   ├── placement.rs
│   │   └── shaft_faces.rs
│   ├── escalators.rs                  ← escalators.rs
│   ├── flicker.rs                     ← flicker.rs
│   ├── game_modes.rs                  ← game_modes.rs
│   ├── lighting.rs                    ← lighting.rs
│   ├── logic.rs                       ← logic.rs
│   ├── logic/                         ← logic/
│   │   ├── choices.rs
│   │   ├── diagnostics.rs
│   │   ├── fields.rs
│   │   ├── fields/
│   │   │   └── agents.rs
│   │   ├── references.rs
│   │   └── sheet.rs
│   ├── mounting.rs                    ← mounting.rs
│   ├── physical.rs                    ← physical.rs
│   ├── physical/                      ← physical/
│   │   ├── appearance.rs
│   │   ├── controls.rs
│   │   ├── fields.rs
│   │   ├── mechanism.rs
│   │   ├── profile.rs
│   │   ├── shape.rs
│   │   ├── targets.rs
│   │   ├── view.rs
│   │   └── view/
│   │       ├── appearance.rs
│   │       ├── collider.rs
│   │       ├── collider/
│   │       │   └── projection.rs
│   │       ├── mechanism.rs
│   │       └── model.rs
│   ├── prop_hunt.rs                   ← prop_hunt.rs
│   ├── prop_hunt/                     ← prop_hunt/
│   │   ├── commands.rs
│   │   ├── input.rs
│   │   ├── models.rs
│   │   └── starts.rs
│   ├── railings.rs                    ← railings.rs
│   ├── railings/                      ← railings/
│   │   └── footing.rs
│   ├── reuse.rs                       ← reuse.rs
│   ├── reuse/                         ← reuse/
│   │   ├── details.rs
│   │   ├── details/
│   │   │   └── placement.rs
│   │   ├── members.rs
│   │   ├── members/
│   │   │   └── capture.rs
│   │   ├── prefabs.rs
│   │   ├── styles.rs
│   │   └── variation.rs
│   ├── scripting.rs                   ← scripting.rs
│   ├── scripting/                     ← scripting/
│   │   └── scope.rs
│   ├── signs.rs                       ← signs.rs
│   ├── spawns.rs                      ← spawns.rs
│   ├── spawns/                        ← spawns/
│   │   ├── diagnostics.rs
│   │   ├── fields.rs
│   │   └── sheet.rs
│   ├── stairs.rs                      ← stairs.rs
│   ├── templates.rs                   ← templates.rs
│   └── transform.rs                   ← transform.rs
├── ui.rs                              Workspace drawing, focus and input hit targets
├── ui/
│   ├── build_progress.rs
│   ├── components.rs
│   ├── components/
│   │   ├── choices.rs
│   │   ├── choices/
│   │   │   └── targets.rs
│   │   ├── events.rs
│   │   ├── fields.rs
│   │   ├── horde_spawns.rs
│   │   ├── horde_windows.rs
│   │   ├── manage.rs
│   │   └── page.rs
│   ├── controls.rs
│   ├── controls/
│   │   ├── names.rs
│   │   └── targets.rs
│   ├── dock.rs
│   ├── gameplay.rs
│   ├── gameplay/
│   │   └── sheets.rs
│   ├── geometry.rs
│   ├── inspector.rs
│   ├── layout.rs                      ← layout.rs
│   ├── library.rs
│   ├── navigation.rs
│   ├── prop_hunt.rs
│   ├── prop_hunt/
│   │   └── models.rs
│   ├── runtime.rs
│   ├── safety.rs
│   ├── scripts.rs
│   ├── transform.rs
│   └── workspace.rs
├── verification.rs                    Explicit native verification driver
├── viewport.rs
└── viewport/
    ├── camera.rs
    ├── dragging.rs                    ← dragging.rs
    ├── overlay.rs
    ├── picking.rs
    ├── picking/
    │   ├── play.rs                    ← viewport/play_picking.rs
    │   ├── terrain.rs                 ← viewport/terrain_picking.rs
    │   └── wall.rs                    ← viewport/wall_picking.rs
    ├── preview.rs                     Preview worker and scene reuse
    ├── preview/
    │   ├── audit.rs
    │   ├── lighting.rs
    │   ├── progress.rs
    │   ├── reuse.rs
    │   └── timing.rs
    └── test_runtime.rs                Viewport handoff, renderer lifetime and return to editing
```

</details>

## Map compiler

Keep the [CLI](../src/map_compiler/application.rs) and [editor](../src/editor/process.rs)
on the same [job API](../src/map_compiler/job.rs). Extract the steps of
[`build_inner`](../src/map_compiler/mod.rs#L334) into private children of
`build`. Preserve cancellation, the asset snapshot, read-only verification
and the [final publication checks](../src/map_compiler/publication.rs).

Keep `geometry_check::dispatch_cli` available to [the player](../src/main.rs#L40)
through a re-export. Editor Safety continues to call the checker directly.
Keep the Python repair tool at its existing path.

<details>
<summary>39 files under map_compiler</summary>

```text
src/map_compiler/
├── mod.rs                             Public entry points, BuildRequest, reports and version constants
├── application.rs                     CLI arguments and run_cli
├── asset_inputs.rs
├── build/
│   ├── mod.rs                         + build_inner, MemberPlan and operation order
│   ├── capabilities.rs                + required_capabilities and package declarations
│   ├── dependencies.rs                + Material resolution, model closure and asset checks
│   ├── entries.rs                     + prepare_entries, blob inventory and storage reporting
│   ├── identity.rs                    + BuildInputs, fingerprint and dependency differences
│   ├── reuse.rs                       + reuse_current and member reuse decisions
│   └── world.rs                       + prepare_world and navigation coordination
├── distribution.rs                    Complete project export
├── events.rs                          Machine-readable terminal events
├── geometry_check.rs                  Public checks and common Checker state
├── geometry_check/
│   ├── cli.rs                         + dispatch_cli, options and terminal reporting
│   ├── colliders.rs                   + Spatial index, candidate filtering and overlap checks
│   ├── construction.rs
│   ├── findings.rs                    + Finding, Marker, Severity and CheckReport
│   ├── joints.rs                      + Wall joints and emitted triangle matching
│   ├── openings.rs                    + Opening fit and wall intersections
│   ├── perimeter.rs                   + Room boundaries and leak checks
│   ├── repair.rs
│   ├── repair_alignment.py
│   ├── routes.rs
│   ├── seams.rs
│   └── surfaces.rs                    + Coplanar candidates and duplicate surfaces
├── job.rs                             Typed editor and terminal operations
├── navigation.rs                      Offline bake using engine surfaces and collision
├── navigation_cache.rs
├── package_debug.rs
├── progress.rs                        Per-job progress and cancellation
├── project.rs                         Single-member planning
├── project_cache.rs
├── project_cache/
│   └── sibling.rs
├── project_spool.rs
├── publication.rs                     Final source, asset and destination guards
├── source.rs
├── storage.rs                         Prop factoring and archive size selection
├── validation.rs                      + admit_build_level, validate_reader and record checks
└── verification.rs                    Read-only comparison with captured inputs
```

</details>

## Migration order

**Renderer complete.** Step 1 and the renderer part of step 4 are done.
Steps 2, 3 and 5 and the level and entity work in step 4 remain planned.
The original 40–80 hour estimate covered all five steps including validation.

| Step | Change | What to verify before moving on |
| --- | --- | --- |
| 1 | **Complete.** Separate GPU budgeting, staged upload and commit, renderer passes and world encoding. | Admission still counts the displayed and incoming worlds together. Cancelling or failing an install leaves the displayed world usable. |
| 2 | Separate the session, carry helpers, shared UI measurements and travel records. Update both Play and Test Map consumers together. | The editor and checkpoint code no longer import `game::app`. Check movement, pickup, travel and Test Map return without writing the user's profile. |
| 3 | Separate editor action routing, drafts, tools, playtest and builds. | The same document owns undo, script buffers and saves. Preview and Test Map leave authored files untouched. |
| 4 | **Renderer complete.** CPU geometry, characters and private renderer moves are done. Extract level definitions and entity world methods separately. | Keep Serde names, defaults, entity ordering, geometry output and GPU layouts stable. Check shader includes and test registrations after every move. |
| 5 | Split build steps and geometry checks. | Use the native editor for a fresh build and the [CLI](MAP_COMPILER.md#command-line-contract) to verify it against the same source. Check reuse on a second unchanged build, cancellation before publication and validation without a GPU. |

### Constraints on the move

- [`build.rs`](../build.rs#L35) hashes normalized paths and bytes under
  `src/engine` and `src/map_compiler`, excluding `tests` directories and four
  exact compiler paths. Keep `application.rs`, `events.rs`, `progress.rs` and
  `job.rs` at the compiler root. Moving hashed files changes
  [compiler identity](../src/map_compiler/mod.rs#L816). Expect a fresh build
  before testing cache reuse. A source move alone needs no package format bump.
- [Development checkout detection](../src/engine/paths.rs#L81) checks
  `src/bin/places-editor.rs` and `src/engine/paths.rs`. Retain both paths,
  the binary names and the [compile-before-window dispatch](../src/bin/places-editor.rs#L3).
- Review `#[path]`, `include_str!`, `include_bytes!`, module visibility and
  relative imports with each move. Keep the duct metadata beside `ducts.rs`,
  and the SMAA shaders, source note and license together. Check Rust test
  discovery for each owner. Future editor and compiler tests belong in
  `src/editor/tests/` and `src/map_compiler/tests/` when needed.
- Update [Architecture](ARCHITECTURE.md) and the affected [Engine](ENGINE.md),
  [Game](GAME.md), [Editor](EDITOR.md) or [Map Compiler](MAP_COMPILER.md) guide
  with each implemented change. Run focused checks first, then the required
  workspace and release checks for the changed code. Keep full-map and native
  visual checks in explicit developer runs.
