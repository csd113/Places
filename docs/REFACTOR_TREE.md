# Places refactor tree

**All five phases are complete.** Places has [one Cargo package](../Cargo.toml),
two native binaries and four public subsystem roots. The trees show the
current implementation on `0.15.0-dev`, including the renderer decomposition
already in `b3d47390`. See [Architecture](ARCHITECTURE.md) for the flow
between subsystems.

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
│   │   │   ├── text.rs               Bitmap measurements for both native UIs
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

The overview groups siblings on one line. The detailed trees list 961 files.
The [library](../src/lib.rs), [player](../src/main.rs) and [editor binary](../src/bin/places-editor.rs)
bring `src/` to **964 files**, including 888 Rust files, 72 WGSL files, the
duct metadata, a Python repair tool and two SMAA documents.

The original audit at `c6a3582f` counted 847 files. The renderer work added
28 files before `b3d47390`. The table counts changes from that revision.
A move keeps a file's role under a different path. A split gives an existing
responsibility its own source file.

| Area | At `b3d47390` | Same path | Moved | Added by splits | Current |
| --- | ---: | ---: | ---: | ---: | ---: |
| Entry points and library | 3 | 3 | 0 | 0 | 3 |
| Engine, excluding rendering | 328 | 325 | 3 | 38 | 366 |
| Rendering | 185 | 185 | 0 | 1 | 186 |
| Game | 113 | 58 | 55 | 28 | 141 |
| Editor | 222 | 130 | 92 | 7 | 229 |
| Map compiler | 24 | 24 | 0 | 15 | 39 |
| **Total** | **875** | **725** | **150** | **89** | **964** |

## Dependency direction

Each arrow points from a caller to the modules it uses.

```text
game/app          → game/session, game/ui, game/multiplayer, game/persistence, game/travel
editor/playtest   → game/session, player input, presentation and HUD
editor/build      → editor/process → map_compiler/job → map_compiler/build → engine
editor/viewport   → engine/render
game/session      → game/input, game/settings, game/locomotion, engine
engine/render/wgpu → engine/render/cpu, engine/lighting
```

The engine is independent of its three consumers. The binaries choose when
to invoke the compiler. The player frame loop and Test Map can both drive the
same game rules without either one starting the other.

## Major extractions

Line counts include comments and blank lines. Each pair compares the same
file before and after phases 2–5. The last column links to one of the owners
that now carries part of that file's responsibilities.

| File under `src/` | At `b3d47390` | Current | Extracted responsibility |
| --- | ---: | ---: | --- |
| [`game/app/mod.rs`](../src/game/app/mod.rs) | 7,128 | 1,084 | [World commit](../src/game/app/load_commit.rs) |
| [`game/mod.rs`](../src/game/mod.rs) | 4,002 | 29 | [Playable session](../src/game/session/mod.rs) |
| [`game/ui/menu.rs`](../src/game/ui/menu.rs) | 2,200 | 245 | [Menu layout](../src/game/ui/menu/layout.rs) |
| [`game/ui.rs`](../src/game/ui.rs) | 2,065 | 701 | [HUD](../src/game/ui/hud.rs) |
| [`game/settings.rs`](../src/game/settings.rs) | 1,856 | 1,560 | [Key bindings](../src/game/settings/bindings.rs) |
| [`editor/authoring.rs`](../src/editor/authoring.rs) | 2,195 | 1,313 | [Draft and candidate construction](../src/editor/authoring/draft.rs) |
| [`editor/actions.rs`](../src/editor/actions.rs) | 1,944 | 782 | [Modal input](../src/editor/actions/modal.rs) |
| [`engine/level/mod.rs`](../src/engine/level/mod.rs) | 9,887 | 960 | [Authored actions](../src/engine/level/schema/actions.rs) |
| [`engine/entities/mod.rs`](../src/engine/entities/mod.rs) | 6,785 | 1,269 | [Entity installation](../src/engine/entities/install.rs) |
| [`engine/ai/mod.rs`](../src/engine/ai/mod.rs) | 3,554 | 2,123 | [AI decisions](../src/engine/ai/decisions.rs) |
| [`engine/loader/validation/entities.rs`](../src/engine/loader/validation/entities.rs) | 3,367 | 758 | [Binding checks](../src/engine/loader/validation/entities/bindings.rs) |
| [`engine/physics/world.rs`](../src/engine/physics/world.rs) | 3,017 | 1,065 | [Fixed step](../src/engine/physics/world/step.rs) |
| [`engine/level/runtime_collision.rs`](../src/engine/level/runtime_collision.rs) | 2,835 | 1,657 | [Ceiling queries](../src/engine/level/runtime_collision/ceiling.rs) |
| [`map_compiler/geometry_check.rs`](../src/map_compiler/geometry_check.rs) | 4,066 | 365 | [Collider checks](../src/map_compiler/geometry_check/colliders.rs) |
| [`map_compiler/mod.rs`](../src/map_compiler/mod.rs) | 2,055 | 255 | [Member build](../src/map_compiler/build/mod.rs) |

## How to read the trees

- **←** identifies the previous path relative to the owner, such as `src/engine/`.
  A directory arrow covers its descendants unless a more specific arrow appears.
- **+** marks a new file for extracted logic or module declarations. Plain
  entries retain their names. Rendering includes the moves from phase 1.
- A file such as `world.rs` can own children in `world/`. The parent coordinates
  operations and re-exports the public interface. Private modules implement
  methods on the same owner and share its state.

## Engine

[`LevelDef`](../src/engine/level/mod.rs) is the single authored level record.
The [schema](../src/engine/level/schema/) keeps definitions and Serde defaults
together. `engine::level` exports those types and coordinates [surface queries](../src/engine/level/surfaces.rs),
collision generation and size estimates. The [loader](../src/engine/loader/validation/mod.rs)
validates the inputs. Package codecs and the compiler consume these contracts.

[`EntityWorld`](../src/engine/entities/mod.rs) owns the handles, event queues
and persistent state used by its installation, action, command, interaction,
simulation and frame methods. [Routes](../src/engine/entities/routes.rs)
own playback. [Scene records](../src/engine/scene.rs) carry neutral pose and
frame data. [`engine::entity`](../src/engine/mod.rs) explicitly exports both
groups. [AI](../src/engine/ai/mod.rs) and [physics](../src/engine/physics/world.rs)
keep their state and update order local. See the [engine guide](ENGINE.md#runtime-systems).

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
The game and editor share [text measurement, fitting and wrapping](../src/engine/render/text.rs).
See [renderer ownership](ENGINE.md#renderer-ownership).

<details>
<summary>186 files under engine/render</summary>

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
├── text.rs                            + Shared font measurement, fitting and wrapping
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

The desktop [`FrameLoop`](../src/game/app/mod.rs) and [Test Map](../src/editor/playtest/session.rs)
drive the same [`Game`](../src/game/session/mod.rs) and [`CollisionWorld`](../src/game/session/world.rs).
The session owns movement, stance, player models, local gameplay and same-member
elevator transfers. It takes input and a session role without importing the
desktop app, editor or LAN transport. See [the play loop](GAME.md#the-play-loop).

| Responsibility | Ownership |
| --- | --- |
| Carry | [Shared placement and grip helpers](../src/game/session/carry.rs) serve both drivers. [The app](../src/game/app/carry_runtime.rs) coordinates replica delivery. |
| Checkpoints and travel | [Snapshots](../src/game/persistence/checkpoint.rs) include the player pose and [cargo and resident records](../src/game/travel/cargo.rs). [Live items](../src/game/app/elevator_cargo.rs) stay with the app. |
| LAN presence | [Multiplayer](../src/game/multiplayer/presence.rs) owns messages and avatar updates. [The UI](../src/game/ui/presence.rs) borrows a view for drawing. |
| Settings | [Names](../src/game/settings/player_name.rs) and [bindings](../src/game/settings/bindings.rs) share one set of rules across consumers. |
| Horde | [Gameplay](../src/game/session/zombie_horde.rs), [network checks](../src/game/multiplayer/horde.rs) and [HUD](../src/game/ui/horde.rs) have distinct owners. |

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
│   ├── spawn.rs                       ← play_spawn.rs  ·  Spawn, Play Here and checkpoint poses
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

[Actions](../src/editor/actions.rs) route commands to the active [tool](../src/editor/tools/)
or [authoring form](../src/editor/authoring.rs). The [document](../src/editor/document.rs)
validates candidate edits and owns source data, history, script buffers and
saves. It also owns the [music box placement preset](../src/editor/document/physics_placement.rs).
[Playback](../src/game/session/audio/christmas.rs) belongs to the game.

[Playtest](../src/editor/playtest/mod.rs) prepares a private snapshot and
runs the disposable session. The [viewport](../src/editor/viewport/test_runtime.rs)
owns the renderer handoff. [Build coordination](../src/editor/build/mod.rs)
tracks compiler results, feedback and package sessions. Native [verification](../src/editor/verification.rs)
drives the editor's controls and observes their state. See [editor ownership](EDITOR.md#what-belongs-to-the-editor).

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

The [CLI](../src/map_compiler/application.rs) and [editor](../src/editor/process.rs)
use the same [typed jobs](../src/map_compiler/job.rs). [`build_inner`](../src/map_compiler/build/mod.rs)
coordinates the captured inputs, cancellation, member reuse, preparation and
[publication checks](../src/map_compiler/publication.rs). The engine defines
the [`BuildInputs` record](../src/engine/package/catalog_inputs.rs). The
compiler computes and compares [identities](../src/map_compiler/build/identity.rs).
[Verification](../src/map_compiler/verification.rs) remains read-only.

[`geometry_check`](../src/map_compiler/geometry_check.rs) explicitly re-exports
[`dispatch_cli`](../src/map_compiler/geometry_check/cli.rs) for [the player](../src/main.rs).
[Editor Safety](../src/editor/safety.rs) calls the checker directly. The
[Python repair tool](../src/map_compiler/geometry_check/repair_alignment.py)
stays with the checks. See [the build sequence](MAP_COMPILER.md#what-a-build-does).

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
│   ├── identity.rs                    + Build input identities, fingerprint and differences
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
├── project_cache.rs                   Project member reuse and cache admission
├── project_cache/
│   └── sibling.rs                     Sibling package reuse
├── project_spool.rs
├── publication.rs                     Final source, asset and destination guards
├── source.rs
├── storage.rs                         Prop factoring and archive size selection
├── validation.rs                      + admit_build_level, validate_reader and record checks
└── verification.rs                    Read-only comparison with captured inputs
```

</details>

## Migration order

All five phases are complete. The original planning estimate no longer applies.

| Phase | Status | Boundary |
| --- | --- | --- |
| 1 · [Rendering](#rendering) | Complete | CPU preparation and GPU installation have separate owners. Admission counts both worlds until commit. |
| 2 · [Game](#game) | Complete | Play and Test Map share the session. Checkpoints and editor playtesting are independent of `game::app`. |
| 3 · [Editor](#editor) | Complete | The document owns editable state. Tools and playtesting use transient state. |
| 4 · [Engine](#engine) | Complete | Authored data, AI, entity updates, validation, physics and collision have focused modules under their original owners. |
| 5 · [Map compiler](#map-compiler) | Complete | CLI and editor share the build, verification and geometry checks. |

### Constraints on future moves

- [`build.rs`](../build.rs) hashes normalized paths and bytes under
  `src/engine` and `src/map_compiler`, excluding `tests` directories and four
  exact compiler paths. Keep `application.rs`, `events.rs`, `progress.rs` and
  `job.rs` at the compiler root. Moving hashed files changes
  [compiler identity](../src/map_compiler/build/identity.rs). Expect a fresh build
  before testing cache reuse. A source move alone needs no package format bump.
- [Development checkout detection](../src/engine/paths.rs) checks
  `src/bin/places-editor.rs` and `src/engine/paths.rs`. Retain both paths,
  the binary names and the [compile-before-window dispatch](../src/bin/places-editor.rs).
- Review `#[path]`, `include_str!`, `include_bytes!`, module visibility and
  relative imports with each move. Keep the duct metadata beside `ducts.rs`,
  and the SMAA shaders, source note and license together. Check Rust test
  discovery for each owner. Add future editor and compiler tests under a
  `tests/` directory in the owning subsystem.
- Update [Architecture](ARCHITECTURE.md) and the affected [Engine](ENGINE.md),
  [Game](GAME.md), [Editor](EDITOR.md) or [Map Compiler](MAP_COMPILER.md) guide
  with each implemented change. Run focused checks first, then the required
  workspace and release checks for the changed code. Keep full-map and native
  visual checks in explicit developer runs.
