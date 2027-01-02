# How Places fits together

Places is a first-person sandbox engine. One Rust crate supplies two applications,
**Places** and **Places Editor**. Four modules share the work.

- the **engine**, which owns the shared scene, assets, simulation and
  [renderer](ENGINE.md#renderer-ownership);
- the **game**, whose [play loop](GAME.md#the-play-loop) handles input and
  coordinates movement, interaction and presentation;
- the **editor**, which lets an author change the editable source; and
- the **Map Compiler**, which turns that source into the package the game loads.

The editor authors [actor lifetimes and encounter scopes](EDITOR.md#actor-lifetimes-and-encounter-scopes).
The compiler records the [required capability](MAP_COMPILER.md#gameplay-capabilities).
The engine owns [live membership and route progress](ENGINE.md#actor-lifecycle-and-route-ownership).
The [play loop](GAME.md#the-play-loop) and Test Map apply those changes to
physics and rendering.

A **package** is the compiled `.placesmap` file. It is a ZIP archive carrying
the validated level, prepared geometry, collision and navigation. The player
and editor use the same [real-time lighting](ENGINE.md#real-time-lighting)
on this geometry. The **asset catalog** is
`assets/catalog.json`, the data file that maps stable ids such as `core:desk` to
model and [PNG or WebP texture files](ENGINE.md#what-the-engine-owns).
[Worn finishes](ENGINE.md#worn-surface-materials) are separate materials
with their own previews, relief and UV response where applicable.
The [Beach guide](ENGINE.md#beach-assets) covers coastal surfaces and rigs.
The [Frutiger Aero guide](ENGINE.md#frutiger-aero-assets) covers the panel
grid, fitted artwork and paired door placements.
Level loading shares the runtime CPU workers across independent image decodes.
A texture ceiling change also prepares images for players and other characters
that stay in the world. Scene scale can change without a texture upload.

## One walk through the whole system

Use the [Reading Room walkthrough](https://github.com/csd113/Places/wiki/Build-your-first-map)
to follow one Places 0.15.0 level through the editor, compiler and game.

1. In **Build/Edit Levels → New Map**, name the project `Reading Room` and
   choose its parent folder. The editor creates the `reading_room` project
   and entry level. Select the floor, choose **Surface**, select a finish
   and choose **Apply**. Check the result under **Authored lighting**.
2. **Test Map** prepares the current level and script buffers in memory.
   **Play Here** changes only the starting pose. Press **Esc** to return.
3. **Build Map** saves the project and runs a compiler job inside the editor.
   It writes `levels/reading_room.placesmap` under the project folder.
   The package holds a manifest, the prepared world and the validated
   `semantics.json` record. The player can load it independently.
4. **Project/Export → Show folder** locates the file. In Places, choose
   **Explore → Import file**, select it and open **Reading Room**.
   Check the saved start, surface and light in the running game.
5. **Export complete project** includes the editable sources and all levels.
   The [integrated compiler](MAP_COMPILER.md#complete-export-and-recovery)
   can check the export against the saved project.

The [editor preview worker](../src/editor/viewport/preview.rs) prepares
visible objects for editing or a scene for lighting preview and Test Map.
Drawing and picking use the same [fixture placement](../src/engine/lighting/placement.rs).
The worker retains one scene. The [preview cache](../src/engine/render/cpu/preview_cache.rs)
checks which products it can carry into a changed scene.
A fixture edit can [reuse the resident scene](../src/editor/viewport/preview/lighting.rs).
Unloading a Test or Draft clears that permission before restoration.
Test Map runs the unsaved map without writing a package. On an exact
repeat, the [test worker](../src/editor/playtest/prepare.rs) can reuse static
collision and navigation while rebuilding the simulation.
The script checker and the test use the same [snapshot routine](../src/editor/document/scripts.rs).
Once the renderer finishes reading the snapshot, the editor hands it to the
test session. The editable document and undo history stay in the editor.

For [builds and exports](EDITOR.md#saving-and-building), the
[editor footer](../src/editor/ui/build_progress.rs) displays stage-local work
from a [job context](../src/map_compiler/job.rs). The UI samples progress
and joins the worker for the terminal result. The [terminal adapter](MAP_COMPILER.md#command-line-contract)
offers human output, JSON and newline-delimited events. Both report the same
publication or reuse decision. The [error log](../src/editor/build/feedback/error_log.rs)
belongs to the retained failure and stays independent of later build receipts.

## Dependency direction

[Prop Hunt](EDITOR.md#prop-hunt) uses immutable [mode copies](../src/engine/rules/game_mode.rs)
and level-owned team starts. The engine checks the [placed model](../src/engine/rules/prop_hunt.rs)
and the compiler declares [the capability](MAP_COMPILER.md#prop-hunt).
The [game host](GAME.md#prop-hunt) owns the clock, teams and action decisions.
It sends a separate view to each connection over the existing LAN session.

For Zombie Horde, the [editor](EDITOR.md#zombie-horde-progression) authors
door prices, round rules and intermission length. The [compiler](MAP_COMPILER.md#what-a-package-contains)
checks room access and declares the package capability. The
[engine](ENGINE.md#zombie-horde-progression) owns the run, player balances
and the lifetimes of robots and defeated actors. The game reports installed
boards by entry. The engine waits for the last board to come off and samples
the window clip from the traversal clock used for collision. The [game](GAME.md#lan-play) projects the same host
world and individual player state to up to three guest connections.

The [crate root](../src/lib.rs) exposes four subsystems in one package.
The arrows below point from each caller to the code it uses.

```text
game/app         → game/session, game/multiplayer, game/persistence, game/travel, game/ui
editor/playtest  → game/session, game/input, game/presentation, game/ui
editor/viewport  → engine/render
editor/build     → editor/process → map_compiler/job → map_compiler/build → engine
game/session     → game/input, game/settings, game/locomotion, engine
```

The [playable session](../src/game/session/mod.rs) owns the player and
installed collision world. The native loop and [Test Map](../src/editor/playtest/session.rs)
supply their own input, timing and lifetime. A session can run without the
desktop app, a LAN connection or an editor document. The two interfaces
share [bitmap text measurements](../src/engine/render/text.rs).

**Places** runs the game. **Places Editor** runs the workspace and the
[compiler](MAP_COMPILER.md). Its [entry point](../src/bin/places-editor.rs)
dispatches `compile` before window, graphics or user-session initialization.
Both compiler entry points use [typed jobs](../src/map_compiler/job.rs) with
per-operation progress, cancellation and a CPU budget. The engine owns scene
and package types, placement, visibility, light sources and real-time shading.
Compilation and verification work without a GPU. The compiler and editor
share the [CPU geometry builder](../src/engine/render/cpu/level_build.rs).
The native [renderer](../src/engine/render/wgpu/renderer.rs) consumes its
products through the [facade](../src/engine/render/facade.rs) and coordinates
[world drawing](../src/engine/render/wgpu/world.rs). Shared lighting policy
lives in [engine lighting](../src/engine/lighting/mod.rs). The
[GPU implementation](../src/engine/render/wgpu/lighting/mod.rs) owns its
buffers, bindings and dispatches.

Both [workspaces](EDITOR.md#basic-and-advanced-authoring) share one [document](../src/editor/document.rs) and
revision. A raw tree preserves the source and a validated view supplies
`LevelDef`. The project session keeps each visited level's history,
selection and savepoint alongside script buffers. The [command history](../src/editor/document/commands.rs) groups compound edits in a single undo step. Edits address an owner and
a revision. The [workspace](../src/editor/ui/workspace.rs) exposes the same
visible commands, field values, targets and disabled reasons for pointer,
keyboard and [native inspection](EDITOR.md#developer-diagnostics). Preview
jobs and Test Map use private snapshots. **Play export** starts the game with
isolated state and the selected published level.

The editor keeps [Basic room selection](EDITOR.md#basic-authoring) in the
workspace. Its [perimeter planner](../src/editor/document/wall_edit/perimeter.rs)
subtracts shared intervals by elevation and resolves corners against the
proposed walls before one checked document edit. The engine and compiler
receive rectangular walls or a [directed wall](ENGINE.md#directed-walls)
with two endpoints. The level frame also drives [oriented collision](MAP_COMPILER.md#directed-wall-collision),
material assignment, mounting, trim, navigation, sight and sound. [Admission](MAP_COMPILER.md#what-a-build-does)
keeps the section order for height, finish and contact ownership. The level
selects the roof on the wall's storey before rendering combines compatible
exposed faces. [Contact clipping](../src/engine/render/cpu/geometry/contact.rs)
keeps the original section's frame on slopes and arches and checks
triangle winding against the source face.
Admission accounts for wall crossings and cuts in floors and ceilings.
The editor and geometry checker share the level's opening fit query.
Pointer and [numeric opening placement](EDITOR.md#basic-authoring) use
the same wall edit and history entry. The [passage form](EDITOR.md#construction-generators)
uses the same room-local shell profiles as interactive construction.
The [editor's Safety review](../src/editor/safety.rs) bounds its grid size
and estimated collision work separately before running the shared checker.
The [model review](../src/editor/safety/models.rs) also bounds triangle
storage and spatial comparisons independently and reports incomplete scans.
Guest staging and sound paths take absolute clearances from the same
wall cuts, with live collision and hearing policy in the entity system.
Arc walls supply the same chord endpoints to contacts, trim, mesh and
collision. [Compiler checks](MAP_COMPILER.md) measure box coverage along
those chords. Archway faces and collision share the block's absolute base.

The [editor's room and water controls](EDITOR.md#room-and-water-audio)
store optional installed IDs. The [compiler](MAP_COMPILER.md#installed-audio)
and package reader check the same selections and file identities.
[WorldAudio](../src/game/session/audio.rs) shares contact, ambience and
[music selection](GAME.md#listening-in-a-place) between the player and Test Map.
The [audio engine](ENGINE.md#room-acoustics-and-playback) owns enclosure and
opening queries, playback resources and the native output mix. Gameplay
hearing keeps its own stimuli, independent of the player's volume controls.

[Level geometry](ENGINE.md#what-the-engine-owns) resolves the top finish
and exposed parts of ramps and stairs. The [surface queries](../src/engine/level/surfaces.rs)
resolve room ownership and preserve height breaks on both sides of a
floor seam. Collision retains the supporting storey for each rim.
The [motion validator](../src/engine/loader/validation/motion.rs) uses
source geometry during authoring and the decoded collision record for
an installed visit.
[Player movement](GAME.md) uses these surfaces for tread clearance and
walking pitch. The floor model checks flight barriers along the swept path.
Level geometry also projects decal corners for the loader, editor and renderer. Test and
compiler admission check receivers after the ceiling grid snap. The
[mesh packer](../src/engine/render/cpu/mesh.rs) preserves triangle order
when a world or decal draw crosses a GPU buffer boundary.
The [level trim planner](../src/engine/level/trim.rs) checks explicit
attachments and clips bands at openings. Compiler preparation applies the
plan alongside catalog defaults. Shared scripting and entity validation
still use the game's representation eligibility. Keep application policy
with its owner and the editor, game and compiler integrations thin.

## Data that crosses the boundaries

The central authored type is [`LevelDef`](../src/engine/level/mod.rs). It is both
the JSON schema used by the editor and the semantic record carried in a package.
It includes rooms and construction, props, lights, doors, entities, scripts,
transitions and presentation settings.

An editable project is described by
[`ProjectManifest`](../src/engine/project/mod.rs) in `places.project.json`. It
names member levels and their relative sources, scripts and optional thumbnails.
Each member must still have a matching `LevelDef.id`.

A compiled ordinary map is described by
[`Manifest`](../src/engine/package/manifest.rs). It records the package and
project identity, release version, automatic Places target, compiler
fingerprint, capabilities, dependencies, archive entries and a single world.
All lighting settings use that level's neutral world. The [compiler identity](MAP_COMPILER.md#what-a-build-does)
includes both geometry revision 17 and a hash of the preparation code.
Engine owns the [bounded CPU readers](ENGINE.md#prepared-package-records)
for prepared records. [Compiler validation and reuse](MAP_COMPILER.md#prepared-record-validation)
and [Play](GAME.md#choosing-and-loading-a-place) share these checks. Only
Play attaches runtime assets and submits a world for GPU installation.

A complete project export is described by
[`ProjectPackage`](../src/engine/package/project.rs). It adds a `project.json`
index, shared content-addressed records, a member map for each level, and exact
editable sources. The game can select one member. The compiler can recover the
sources and [check their exact paths and bytes](MAP_COMPILER.md#project-verification)
independently of each member's prepared geometry. **Open Map** uses an
[editor-owned workspace](../src/editor/build/package_session.rs) for embedded
sources. **Update** checks the opened index again before replacing that
archive. **Recover editable project** publishes a new persistent folder.
Compiled single levels have no recovery payload.

Coupled source writes use a [save journal](../src/editor/document/save/staged.rs)
with file identities and byte receipts. Compilation starts only after the
whole save succeeds. The [publisher](../src/map_compiler/publication.rs)
checks captured sources, installed dependencies and the destination before
atomic publication. Recovery checks the archive, staged file inventory and
source bytes. An unrecognized or changed file is retained during cleanup.

On Unix the [Final Build lookup](../src/map_compiler/project_cache/sibling.rs)
can skip a missing sibling. Reuse requires a verified snapshot.

The current format constants are:

| Contract | Current value | Defined in |
| --- | --- | --- |
| Authored level | `places-level`, format 1 | [`LevelDef`](../src/engine/level/mod.rs) |
| Editable project | `places-project`, format 1 | [`ProjectManifest`](../src/engine/project/mod.rs) |
| Map package | `places-map`, package format 3 | [`src/engine/package/mod.rs`](../src/engine/package/mod.rs) |
| Project package | `places-project-package`, format 3 | [`src/engine/package/project.rs`](../src/engine/package/project.rs) |

## Runtime flow

The [player executable](../src/main.rs) dispatches the developer commands
`--check-geometry` and `--repair-geometry` before game startup. See the
[compiler boundary](MAP_COMPILER.md#limits-and-deliberate-boundaries).
Normal play starts in [`game::run`](../src/game/mod.rs). Startup resolves the
asset root and user paths, loads `settings.json`, creates the window and
renderer, then asks [`LevelManager`](../src/engine/loader/manager.rs) what maps
are installed. The [menu](GAME.md#starting-up) draws over a poster or silent loop and starts without a loaded world.
**Build/Edit Levels** [releases the player](GAME.md#starting-up) before starting
the [native editor](EDITOR.md#what-belongs-to-the-editor) from the same
[installation](INSTALLATION.md#0150-hosted-packaging). Both use the engine's
desktop SDL startup and installed assets.
[Explore](GAME.md#choosing-and-loading-a-place) sends discovery and visible
cards to the [catalog worker](../src/game/app/map_import.rs). Selection
starts one cancellable preparation. [LAN play](GAME.md#lan-play) also
binds related member checks to a single open package revision.
The [engine reader](ENGINE.md#loading-a-place)
admits the member, then the game checks for a checkpoint before borrowing
the admitted inputs for material and record decoding. A decision at a
prompt requires a new checked request. The worker prepares the collision
index, actors, draw sources and [acoustics](ENGINE.md#room-acoustics-and-playback).
The game owns the live [`LoadedLevel`](../src/engine/loader/mod.rs), audio
device, input and campaign binding. The [renderer facade](../src/engine/render/facade.rs)
checks the [map GPU budget](ENGINE.md#graphics-budgets-and-residency) for the incoming and
displayed worlds together, including during live graphics changes. The
renderer counts shared texture handles once and uses the same
[receiver plan](../src/engine/render/wgpu/lighting/receivers.rs) for target
sizing and allocation. [Staged uploads](../src/engine/render/wgpu/renderer/upload.rs)
wait for retiring work to finish
before rechecking the live budget. [Prepared world installation](ENGINE.md#prepared-world-installation)
includes movable props and barricades at their restored poses. The game
keeps the displayed world until the renderer accepts the complete scene.
A graphics-only change preserves the running player and entities.
The [loading worker](../src/game/app/loading.rs) checks the fixed prop
owners after elevator travel. Draws and ray geometry use the same live
controller indices while the prepared records remain unchanged. The
worker also removes a departed character's static pose from that visit.
Runtime character revisions belong to the [GPU character set](../src/engine/render/wgpu/character.rs)
installed for that visit.

The [editor](EDITOR.md#what-belongs-to-the-editor) uses one control layout for
input and drawing. Only the displayed frame needs UI vertices.
The game owns input, menus, player movement, checkpoints, local LAN sessions and
the application state machine. Its [save writer](GAME.md#saving-and-resuming)
serializes immutable campaign and checkpoint requests. The engine owns scene validation, collision,
navigation, entity components and rendering. Its
[event dispatcher](ENGINE.md#runtime-systems) tracks the source of deferred
interactions for player and editor feedback.
The [Laboratory kit](EDITOR.md#laboratory-kit) uses the engine's shared
[prop physics, load plate and light controls](ENGINE.md#laboratory-assets)
for glassware, the calibration weight, door and signal rails. Its
[model and surface sources](../THIRD_PARTY_LICENSES.txt) identify the
adapted CC0 parts and the wall, ceiling and floor sheets. The editor saves
[logic connections](EDITOR.md#logic-and-linked-exits) as event bindings.
The [engine](ENGINE.md#trigger-occupancy-and-logic) evaluates those bindings.
Its [project checks](../src/engine/project/links.rs) resolve named exits
against every member's saved markers and latches before export.
The game checks [named arrivals](GAME.md#named-arrivals) before installing a
member of a [complete project](MAP_COMPILER.md#project-builds-and-exports).
The compiler and package reader use `event-logic-v1` for these new semantics.
The [Graphics menu](GAME.md#map-locks-and-player-settings) resolves a shared
[preset](../src/engine/quality.rs), player edits and map locks into a graphics
request. The [renderer](ENGINE.md#graphics-budgets-and-residency) owns resource
admission, staging, live changes and sampler fallback. The game reads its
actual presentation mode to show VSync fallback. Optional [Auto quality](GAME.md#auto-quality)
uses those same transactions. The [frame loop](../src/game/app/auto_quality.rs)
owns gameplay timing, temporary choices and the decision to save a stable result.
Auto adjusts lighting one tier at a time under the renderer's memory ceiling.
The [renderer](ENGINE.md#runtime-systems) selects the window's color format
and keeps the scene and HUD on the same output path. It can submit
offscreen shading before acquiring a drawable. In Immediate mode with
one frame of latency, it retires the previous GPU submission after
presenting the current frame.
The [game](GAME.md#the-play-loop) separates overlapping interaction
names in the HUD after testing visibility in the world.
[Arched passage shading](ENGINE.md#arched-passage-shading) joins the inner
surface across mesh boundaries during geometry preparation.
[Real-time lighting](ENGINE.md#real-time-lighting) owns placement, visibility,
[shadow residency](../src/engine/lighting/shadows.rs) and
[probe scheduling](../src/engine/lighting/indirect.rs).
[Moving sources](../src/engine/lighting/sources/moving.rs) report each
changed light's previous and current reach separately. Both grids test
the beam cone or lamp radius with their own bounce margin. The renderer
tracks [light-list membership](../src/engine/render/wgpu/lighting/records.rs)
separately from radiance. Light reach and capacity determine shadow
resolution. The [local beam](../src/engine/render/wgpu/flashlight.rs)
reuses depth while the projection and caster coverage hold.
The peer beam also supplies depth to diffuse probes. Changes in that
depth can refresh the beam's bounce while preserving visibility planes.
Both probe grids retain world-space samples as the view moves. The
[lighting field](ENGINE.md#real-time-lighting) sizes the grids from
room bounds and [recessed floor geometry](../src/engine/level/runtime_collision/physics.rs).
It admits additional sites only in open space above the local floor.
The field prioritizes jobs, and the GPU checks stored radiance and
dependency changes before resting a site. The [probe shader](../src/engine/lighting/probe_radiance.wgsl)
checks primary and bounce segments independently against accumulated
rigid and posed motion. It sums installed lights in source order and
can reuse the sum up to the first changing contribution.
[Entity lighting](../src/engine/lighting/entity_probes.wgsl) combines three
directional probe samples per character or movable prop with the strongest
visible local lighting. The [renderer](../src/engine/render/wgpu/lighting/entities.rs)
caches the local contribution separately from probe updates and shares
the combined RGB gradients across views. The [material shader](../src/engine/render/wgpu/world_fragment.wgsl)
uses those gradients for diffuse shading and sheen. The same gather
estimates the visible light blocked by each actor. The main screen pass
[projects shadows](../src/engine/lighting/entity_shadows.wgsl) onto nearby
floors and walls using [posed proxies](../src/engine/render/wgpu/lighting/entities/proxy.rs),
[rigid prop silhouettes](../src/engine/render/wgpu/lighting/entities/rigid.rs)
and [local blocker planes](../src/engine/render/wgpu/lighting/entities/receivers.rs).
It combines overlapping silhouettes before resolving ambient occlusion
and reflections. [Movable props](ENGINE.md#movable-prop-lighting) stay on
the probe path at rest and in motion. By default, moving a mesh leaves
world lighting and reflection caches intact. Its attached lights still report changes.
The [shadow classifier](../src/engine/render/wgpu/lighting/shadow_classify.wgsl)
can reuse exact visibility for stationary point lights independently of
changes to their radiance. With real character self shadows enabled,
the [self-occlusion pass](../src/engine/render/wgpu/posed_ambient.rs)
tracks pending vertex ranges per actor and resolves them before use.
[World diffuse sampling](../src/engine/lighting/probe_sampling.wgsl)
checks live geometry when a plane test is inconclusive. Below Maximum,
small static props use up to four fine-grid probes. Structural surfaces
can seek additional support through openings. The
[receiver passes](../src/engine/render/wgpu/lighting/receivers.rs) share
static triangle searches and track the [rigid tree slots](../src/engine/lighting/transport/tracing/bodies.rs)
referenced by cached paths. The
[visibility cache](../src/engine/lighting/probe_paths.wgsl) tracks which
individual paths can safely reuse an exact result. The visibility pass
uses confirmed fine-grid support to defer radiance reads for weak samples.
Planar and cube captures consult the refreshed main triangle index.
Planar receivers run within the padded capture bounds rounded out to
whole tiles. The
[ray hierarchy](../src/engine/lighting/transport/bvh.rs) omits fully
transmissive sheets while preserving the original surface indices.
The main opaque pass records individual fine-grid paths once the
view settles. Moving views still share triangle lists and can skip
absent probe sites using a current mask for the cell. With spare
memory on Apple silicon, the eye and planar capture can each reuse their
own previous indirect result when the sampling footprint is unchanged.
Compatible coplanar pixels can share the current diffuse result below
Maximum. [Screen rays](../src/engine/lighting/screen.rs) can give way to
the filtered cube for weak specular responses. Water can resolve diffuse
light before shading the current waves.
On Apple silicon the [pool capture](ENGINE.md#pool-reflections) can use
the current eye's opaque depth to limit reflected shading. The probe
scheduler can move a routine sweep one frame to avoid a capture. The
[visibility pass](../src/engine/render/wgpu/pool_visibility.rs) borrows
the mirror queue before lighting starts. Optional shadow and diffuse
histories use negotiated device limits and spare scene memory.
Each view shares visibility decisions and depth between passes with
matching coverage. Reflected opaque geometry can use the clipped depth
from the [receiver pass](ENGINE.md#real-time-lighting). The main eye prepares the
[transparent draw order](ENGINE.md#prepared-world-installation) once.
The receiver pass can prioritize one horizontal water sheet while
colour and emission retain the sorted order. On Apple silicon, Metal can use
a larger main-view index, smaller workgroups for the first pass and a
specialized [opaque shader](../src/engine/render/wgpu/world_fragment.wgsl)
that reads the receiver pass's material normals and diffuse answers.

Shared geometry code matches [clipped grid edges](../src/engine/render/cpu/geometry/contact.rs),
splits ceilings at the final wall tops and closes [door panel joints](../src/engine/render/cpu/doors.rs)
for drawing and lighting. The [direct pass](../src/engine/render/wgpu/lighting/direct.wgsl)
can use complete local shadow maps for both opaque and translucent
architecture in the main view. Reflection captures use this path
for opaque architecture.
Models and uncertain faces retain the live contact query.
The [receiver shadow history](../src/engine/render/wgpu/lighting/receiver_history.rs)
reuses definitive outcomes at identical stationary receivers. In motion
the main view can share fresh shadow decisions on nearby coplanar
surfaces with stable light faces. The [shadow renderer](../src/engine/render/wgpu/lighting/shadows.rs)
groups faces by layer and draws only within the dirty tiles. A pending
cube face uses live geometry while its clean neighbours retain depth.
The scheduler reserves capacity for overdue motion so that vacated areas
recover during continuous activity. The [wgpu renderer](../src/engine/render/wgpu/lighting/)
owns device admission, resources and pass execution. Doors, panels and lifts
retain their full caster geometry. [Pool reflections](ENGINE.md#pool-reflections)
share the planar capture with mirrors. The [reflection scheduler](../src/engine/lighting/reflections/refresh.rs)
limits reuse by motion and lighting tier. The stored projection and
coverage let water fall back to local probes as new areas become visible.
Cube captures prioritize visible receivers and track changed faces using
object, emitter and shadow bounds. The [filter](../src/engine/render/wgpu/reflections/filter.rs)
publishes coherent images after restoring untouched faces.
Water blends over the scene directly. Only glass uses the opaque snapshot.
Common geometry groups water by height and recovers triangle membership
from the prepared volume definitions and indexed mesh. The GPU upload
keeps distinct wet and dry corners even on a shared edge. The renderer
checks individual sheet bounds when choosing a visible reflection plane
and uses its padded footprint to cull draws in the reflected view.
[Reflection routing](../src/engine/render/cpu/reflections.rs) keeps
fixture and decal sheet indices separate from level material indices.
The [post-processing pipeline](../src/engine/render/wgpu/postprocess.rs)
can resolve the scene and composite the HUD in one pass before presentation.

For [LAN play](GAME.md#lan-play), the optional [pre-game lobby](../src/game/multiplayer/lobby.rs)
uses Explore's catalogue and the existing session connections. The host
owns the ballot, deadline and result. The [load coordinator](../src/game/app/lan/lobby.rs)
admits the winning revision before those same connections offer it to guests.
During play the game samples the host world and the session worker
schedules framed messages on the socket. The
[engine](ENGINE.md#runtime-systems) identifies reset bodies and routes
interaction messages to the initiator. The game owns visit lifetimes,
prop versions and linked travel deadlines. On arrival it seeds shared
trigger occupancy from the accepted destination and fresh visits there.
During package transfer the [transport](../src/game/multiplayer/transport.rs)
bounds idle waits within the [package worker's](../src/game/multiplayer/package.rs)
stream deadline. The game shares wave requests, stance and
[interaction state](GAME.md#lan-play). The [character animator](ENGINE.md#runtime-systems)
uses the [hold solver’s](../src/engine/physics/hold.rs) target orientation
and fits visible hands to the displayed item after gameplay resolves sockets.
First-person carry shows the prop alone. Only the separate
[weapon view](../src/engine/render/wgpu/renderer/tool_view.rs) can draw local arms.
The [R2 export guide](../assets/entities/mannequin/README.md#hand-animation-source-and-export)
describes the source, bone mapping and supported actions.
[Quick Test](EDITOR.md#quick-test) shares the player's hand and
[interaction sound](../assets/audio/README.md#player-interactions) paths.

The Map Compiler prepares source and publishes packages outside the player.
The editor consumes progress, cache decisions and errors without adding
diagnostic logs to the package. It supplies visible workspace
bounds for authoring frames without changing the camera projection. Its
[authoring tools](EDITOR.md#day-to-day-reference) share the placement floor
with the 3D grid. The editor document derives portable IDs from new level names
and validates destinations before publishing sources and project membership.

The [item physics world](ENGINE.md#runtime-systems) owns the cached shape
bounds, [swept carry motion](../src/engine/physics/hold.rs), pose recovery
and [character joint behavior](../src/engine/physics/ragdoll.rs).
The installed pickup profile can specify internal ballast. The
[item solver](../src/engine/physics/collision.rs) combines its mass and
inertia independently of the displaced water volume.
Game and editor consumers receive live
physical observations and trigger occupancy through the normal frame flow.

The [game loop](GAME.md#the-play-loop) owns the display confirmation timer.
The menu shows the remaining seconds while the player previews a mode change.

## Map controls versus player settings

A map can set independent presentation locks in its authored
`presentation` object: visual style and texture filtering. An omitted field is
unlocked and uses each player's saved setting. `Standard` and `High` are real
locks when written explicitly. The value travels in the authored level and the
package manifest.

All players resolve the same pair through
[`game::presentation`](../src/game/presentation.rs): a lock wins, otherwise the
player's persisted value is used. The map policy is applied when a world
commits, changes when linked travel commits a different member, and is cleared
when the player leaves for the menu. During a load the current world keeps
its sampler until the next world commits. Applying a lock or selecting a
locked row never writes `settings.json`. The Settings screen marks controlled
rows as `(map)` and leaves independent options such as quality, lighting,
resolution and anti-aliasing alone. LAN guests receive the same validated
member package as the host. Each
client still resolves its own local settings where the map is unlocked, so no
extra network field is needed.

## Where the pieces live

| Path | Contents |
| --- | --- |
| [`src/engine/`](REFACTOR_TREE.md#engine) | Shared scene, assets, loader, packages, runtime systems and renderer |
| [`src/game/`](REFACTOR_TREE.md#game) | Playable session, desktop app, persistence, travel, settings, UI and LAN |
| [`src/editor/`](REFACTOR_TREE.md#editor) | Native editor documents, panels, previews, compiler jobs and player sessions |
| [`src/map_compiler/`](REFACTOR_TREE.md#map-compiler) | Offline geometry preparation, publication, source recovery, verification and CLI |
| `assets/` | Installed asset catalog, models, textures and audio |
| `maps/projects/` | Canonical editable projects |
| `maps/compiled/` | Loose local exports; not the source of truth |
| `maps/levels/` | Release map inventory and distribution notes |
| `maps/archive/` | Retired editable sources retained outside the release inventory |
| `tests/` | Python verification scripts and [native and map fixtures](../tests/fixtures/levels/README.md) |

## Read the four guides

- [Engine](ENGINE.md)
- [Game](GAME.md)
- [Editor](EDITOR.md)
- [Map Compiler](MAP_COMPILER.md)

Useful existing references:

- [Editor controls and workflow, including spawn templates](EDITOR.md#basic-authoring)
- [Installation and paths](INSTALLATION.md) and [source verification](INSTALLATION.md#desktop-verification-from-source)
- [Map distribution](../maps/levels/README.md)
- [Native map-building guide for agents](ai-levelbuild-doc.md)

When a change alters subsystem ownership, a dependency, a public API or a data
contract, update the matching guide and this index. Keep commands and links
verified against the current source.
