# Engine

The engine is the shared half of Places. It defines what a place is, loads the
files a place needs, simulates the parts that are not player input, and draws the
scene. The game adds player controls and menus; the editor adds authoring
controls; the Map Compiler adds offline preparation. None of those three are
required for the engine's own types and renderer to work.

A simple example: the game asks the engine's `LevelManager` for a map. The
loader finds the `.placesmap` package, validates its manifest and records,
decodes the level, prepares the CPU scene, and hands back a `LoadedLevel`. The
game then asks the engine renderer to draw that scene and asks the engine
entities to update doors, lights and moving things.

## What the engine owns

The engine owns the **scene schema**, asset resolution, package decoding,
collision, navigation data, entity components, lighting data and rendering.
It does not own the player's menu, key bindings, checkpoint policy or LAN user
interface. Those are game responsibilities.

The game and editor share [desktop SDL initialization](../src/engine/runtime/mod.rs).
On Windows it selects icon group 1 from the resource linked by
[`build.rs`](../build.rs) into each executable. The Mac packager creates
`Places.icns` from the same square [Places artwork](../assets/shared/branding/places.png)
and names it in the app's `Info.plist`.

The main authored type is [`LevelDef`](../src/engine/level/mod.rs). It is the
JSON contract shared by the editor, compiler and package reader. A level names
rooms, walls, floors, props, lights, doors, water, triggers, scripts, transitions
and optional presentation locks. Unknown fields are preserved by editor saves,
but the typed fields are validated before load.

The **asset catalog** is [`assets/catalog.json`](../assets/catalog.json), read by
[`src/engine/assets/mod.rs`](../src/engine/assets/mod.rs). A level refers to a
logical id such as `core:desk`; the catalog resolves that id to a model,
material or texture below the asset root. This keeps authored files independent
of directory layout.

The [texture decoder](../src/engine/materials/image.rs) accepts static WebP and
legacy PNG, with the same 32 MiB encoded limit and preallocation dimension checks.
It preserves straight RGBA8. Colour is filtered in linear light while normal
and mask channels stay numeric. A self-contained glTF 2.0 GLB selects the
`image/webp` buffer view named by [EXT_texture_webp](https://github.com/KhronosGroup/glTF/blob/main/extensions/2.0/Vendor/EXT_texture_webp/README.md).
Declare it in `extensionsUsed` and, without a core PNG or JPEG fallback, in
`extensionsRequired`. A malformed selected image fails decoding even if a
PNG or JPEG fallback for older clients exists. JPEG-only imports remain unsupported.

Level loading uses the [runtime workers](../src/engine/runtime/work.rs) for
independent catalog images and selected embedded atlases. Each batch admits
up to four images and 64 MiB of decoded RGBA8, subject to the existing memory
and worker limits. Larger images use the ordinary checked decoder individually.
Shared GLB atlases reuse decoded pixels by encoded SHA-256. The loader applies
results in model order and the renderer retains ownership of GPU uploads.
Movable props use the same batches before rigid bounds are resolved. Body
insertion and validation still follow authored order.

When graphics settings rebuild a live world, the renderer prepares the
textures for its current players and other runtime characters at the new
quality too. If a character joins, leaves or changes its texture after
texture planning and before the switch, the current world stays active.

Prop and character colour sheets use WebP quality 95 with lossless alpha.
Exclusive surface and decal artwork for Beach, Frutiger Aero, Christmas and
Winter uses that encoding when it reduces file size. Other surfaces, lights,
normal maps, masks
and data textures stay lossless. An embedded prop sheet can use the colour
encoding independently of a shared lossless surface.

Desktop packs can store selected textures or GLBs as byte-exact references to
`assets/shared/packed/`. The [installed asset reader](../src/engine/assets/installed_storage.rs)
reconstructs the original logical file from bounded ranges under the asset
root and checks its length and SHA-256. Model caches still key each elevator
part by its own catalog path. One installed elevator GLB contains the four
named parts and the common embedded atlas. The parts' references recover the
same individual model inputs used in source, so existing motion, placement,
selection, collision and dependency identities are unchanged by storage.

### Laboratory assets

The [Laboratory catalog](../assets/catalog.json) resolves `laboratory:` IDs
under [the environment folder](../assets/environments/laboratory/). Editable
[Blender sources](../assets/references/laboratory/source/) match the GLB
filenames. Each prop uses a 256 × 256 embedded WebP colour atlas. The
[source credits](../THIRD_PARTY_LICENSES.txt) list the CC0 models and surface
maps. Keep the pivot at the centre of the base and measure the entire model
when setting catalog bounds. The two-channel oscilloscope uses
`laboratory:terminal` and includes both probes in its footprint.

The wall and ceiling share a 2048 × 2048 ceramic sheet with two rectangular
panels per two-metre repeat. The floor colour and OpenGL normal share a
one-metre repeat and the same 2048 × 2048 crop. These sheets, the diffuser
and the decals use lossless WebP. The [quality presets](../src/engine/quality.rs)
cap surface edges at 256, 384, 1024 and 2048 pixels from Low through Ultra.
The floor uses the catalog normal strength and sheen.

The cassette housing keeps its opal diffuser in material slot 2. The
observation frame surrounds the existing solid ribbed glass opening.
Keep the sliding leaf on the `carriage` node and the jambs on `frame` so
the `slide_open` clip moves the leaf with its collision box.

The [stock collision boxes](../src/engine/props/model_collision.rs) leave
clear space below the bench top and between the cart uprights. Individual
stair treads provide walkable tops.

The beaker, Erlenmeyer flask and graduated cylinder use
[CGFigures models](../THIRD_PARTY_LICENSES.txt) with the pivot centred
at the base. Each GLB groups both walls in one translucent primitive so
they draw together. The WebP atlas puts graduation marks on the outer wall.
Vertex colours control the tint and opacity of the rim and base.

The [glass impact rules](../src/engine/physics/world/prop_fracture.rs)
use the three catalog IDs to select shared rim, base and shard models.
A gentle set-down leaves the body intact.

The 8 kg calibration weight retains the `laboratory:weighted_cube` ID. Its
0.38 × 0.27 × 0.28 m cuboid includes the bar grip. The floor button uses
a fixed load-bearing box on `plate_base`. The `depress` clip moves the
`plunger` down 60 mm without moving that box. A released
weight must settle with its centre over the sensing area. The fixed box
keeps it asleep while the plunger moves. The first qualifying weight emits
`enter_volume` and removal of the last emits
`exit_volume`. The preset uses these edges to animate itself. Authors can
also target ordinary door and light actions on the same edges. The eight
lenses of a signal rail share material slot 0. Its attached light switches
the lenses from orange to blue.

## Loading a place

[`LevelManager`](../src/engine/loader/manager.rs) discovers compiled packages in
the bundled asset folder and the writable user levels folder. Discovery,
importing and loading are separate steps.

[`world::open`](../src/engine/package/world.rs) checks the manifest, reads
`semantics.json` through the bounded level parser and validates capabilities,
catalog provenance and installed dependencies. For Play, a
`PackageRevision` binds the checked level and catalog to one request. The
worker verifies the file identity and selected manifest again on
reopen before synchronizing the asset cache.

### Prepared package records

The [CPU reader](../src/engine/package/world/prepared.rs) serves Play,
compiler validation, currentness checks and prepared reuse. It verifies
bounded, hashed mesh, prop, collision and navigation records and reconstructs
shared prop streams. The reader checks for cancellation and reserves space
before decoding. Inspection can release mesh data before reading props. Play
keeps the decoded world for installation together with the validated
[`LoadedLevel`](../src/engine/loader/mod.rs) and resolved materials.

Each map contains one neutral world. Vertex colour carries the authored
tint and alpha. The mesh and props carry neither illumination nor addresses
into a lighting texture. Geometry, material coverage and the current pose
supply visibility at runtime. The editor can recover editable sources from
older project archives through its separate [recovery path](MAP_COMPILER.md#project-builds-and-exports).

## Runtime systems

The **entity runtime** under [`src/engine/entities/`](../src/engine/entities/)
owns components and the map-driven event vocabulary. Doors, lights, elevators,
timers, sequences, triggers, spawns and interactions are authored data; the
engine executes them. The game supplies the player and decides when a session
starts or ends.

Local Interact bindings share the entity event queue and its 256-event pump
limit. If the 4,096 slots are full, up to 16 presses can wait for admission.
The current handler can enqueue its synchronous children before the oldest
waiting press takes a free slot. A suspended binding keeps its child reservation.
Further presses receive a busy response while that wait list is full. When a
binding needs more script allowance, it resumes at the first unexecuted
callback with the original target, origin and matched conditions. Reset clears
both queued and suspended work.

Each press and its synchronous children share the selected target's position.
The interaction report counts only work from that press during the call.
A permitted player reset ends the frame. The first light change queues
one click per press, even if another input or a simulation tick runs the action.
The player and editor drain these positions with `take_switch_clicks`.
Resetting to spawn preserves clicks from completed actions until that drain.
Replacing the world or restoring a checkpoint discards them.

Remote presses carry a bounded, visit-specific reply channel through their
child events. Only validated message text goes to that channel. Player-only
actions and run transitions are suppressed for those presses. Other events
processed in the same tick keep their own context.

The **collision** and **navigation** modules turn authored shapes and compiled
records into movement queries. The game owns the player controller and feeds it
engine collision and floor information. AI and scripted actors use the same
scene rules.

Interaction targeting queries current geometry in authored table order. It
skips occlusion for hits that cannot beat an already visible target and shares
the winning exact distance with the caller. Pickup and activation use the same
physical occlusion ray while retaining their own eligibility rules.

Shared AI refreshes its ordered target snapshot before movement and reuses
storage for unchanged identities. AI and creature perception each read the
current stimulus queue at their existing tick phase. Character animation and
attached lights share the first matching frame, with sockets sampled after
that character's pose advances.

The [mannequin travel pack](../src/engine/props/humanoid_motion.rs) supplies
`jump` and `land`. The animator plays `jump` once on entering airborne stance,
holds its final pose during longer falls and blends through `land` on ground
contact when returning to standing or walking. Crouch can take over in
midair, so it blends directly without triggering a landing. During ground
transitions the visual pelvis can rise to keep the
feet clear. This leaves the physical player position and gait clock intact.

For a player wave, the [character animator](../src/engine/render/common/character.rs)
samples locomotion first, then blends in just the right upper arm, forearm and
hand rotations from `Waving_Both_Arms`. Ordinary one-shots still sample the
whole clip. The player wave can advance independently of a stopped gait.

[Item physics](../src/engine/physics/mod.rs) reuses exact shape bounds for
unchanged poses and remembers the last safe recovery sample. It still validates
motion and publishes current trigger paths, held state and sleeping state.
The [carry target](../src/engine/physics/hold.rs) keeps the near face of
a held prop ahead of the player when looking down. It uses the prop's
orientation relative to the view and the projected width of the player hull.
Once the prop reaches the hand, a yaw turn can move its centre at up to 7 m/s
along a clear path. During a jumping turn, horizontal clearance takes
priority within that limit. If the faster sweep hits anything, including a
loose prop, the solver retries at 4 m/s with the usual airborne movement
allowance. Pickup and detours keep their existing speed limits. The prop's
own rotation is limited separately to 8 rad/s.
Rapier continues stepping activated bodies so contacts and moving geometry
can wake them. Authored dormancy remains a separate state.
After a successful group reset, the game can retrieve the sorted body keys
committed by physics to update [LAN ownership](GAME.md#lan-play).

[Character profiles](../src/engine/physics/ragdoll_profile.rs) describe which
bones move and which follow them. For shapes fitted to the mesh, the engine
limits how easily a thin limb can spin by setting a minimum radius of gyration
of 4% of the model span. Mass and contact geometry stay the same. The
[joints](../src/engine/physics/ragdoll.rs) resist relative rotation without
pulling the character toward a preset pose. The hand-built mannequin keeps
its original mass distribution and free joint rotation. Rapier decides when
connected bodies can sleep and wakes them on contact.

Fitted furniture stock uses model-local boxes instead of a full placement
envelope. The player and navigation records retain one conservative world-axis
box per part. Dynamic and carried items use the same parts as an oriented rigid
compound, including splayed legs and braces, with the rendered placement's
rotation and scale. Stock never replaces non-solid placements, an explicit
collider, or a nonstandard collision size. A bare fixed marker on a stock
coffee table or bookshelf is equivalent to an ordinary solid placement.

The **renderer** is split deliberately. [`src/engine/render/common/`](../src/engine/render/common/)
prepares renderer-neutral geometry, material state, camera data and atmosphere.
[`src/engine/render/facade.rs`](../src/engine/render/facade.rs) is the one
`Renderer` type the rest of the engine names, and
[`src/engine/render/wgpu/`](../src/engine/render/wgpu/) owns the GPU backend.
Game code talks to the facade, never to wgpu directly.

### Trigger occupancy and logic

[Volumes](../src/engine/entities/volumes.rs) look up swept player, item and
entity paths in one spatial index. The `carryable` filter checks the authored
pickup policy. The `npc` filter follows live AI and native creature handles.
A `dwell_volume` event fires once per continuous visit after `dwell_seconds`
of simulation time (default 1, maximum 3600). Per-actor visits time each
occupant independently. Aggregate visits last from the first entry to the
last exit. A binding's `once` and cooldown rules still apply.

Optional `logic_nodes` use the existing entity namespace, object state, timer
clock and bounded event queue. A `signal` action names a node and an
`input`. The [node evaluator](../src/engine/entities/logic.rs) emits
`object_state` with key `on` or `off` when the output changes. Reset nodes
also emit a new `on` pulse for each positive input. A map can have 256 nodes.
Delays share the 256 timer slots. See the [editor wiring guide](EDITOR.md#logic-and-linked-exits)
for the input rules.

An optional `arrivals` list holds up to 128 unique marker IDs with floor X/Z
and yaw in degrees. The `level` of a `change_level` action accepts either the
existing map ID string or an object with `id`, `marker` and optional `flags`.
Only the named latch values travel, with at most 32 distinct IDs per exit.
The [project validator](../src/engine/project/links.rs) records arrival IDs,
logic node IDs and kinds, and named exits from bindings and sequence steps.
It resolves the links after reading all members, even when the bounded
snapshot has already released a parsed level. Editor wiring uses the same
destination check. Standalone validation checks only local declarations.
The [game checks the receiving member](GAME.md#named-arrivals) before commit.

### Arched passage shading

The [architecture emitter](../src/engine/render/common/architecture.rs)
uses one elliptical profile for the inner walls and vault. The wall tint
continues through the spring line and blends into the underside tint at the
crown. The [mesh builder](../src/engine/render/common/mesh.rs) joins
shading normals across coincident lining vertices. Mouths and outer faces
keep hard edges. The planar facets define visibility.

### Real-time lighting

[Sources](../src/engine/lighting/sources.rs) resolve fixture profiles,
prop emitters, attached lights, flashlights and global illuminators. Power
belongs to the gameplay controller. One switch can control several
apertures. A scripted caustics change can affect water alone. Visible
emission and light reaching another surface are separate material inputs.

The [renderer](../src/engine/render/wgpu/lighting/mod.rs) uploads the
current sources, selects cached shadow faces and builds a local-light
bitset for each frustum cell. Global sources apply across cells. Raster
depth uses the current geometry, including posed actors and door leaves.
Source and caster changes invalidate affected faces. A missing shadow set
uses geometry visibility. Ambient contact occlusion modulates only the
indirect share of an opaque pixel.

[Diffuse transport](../src/engine/lighting/indirect.rs) uses two scrolling
world-space grids. A compute pass traces 64 directions per updated probe
through static triangles, transformed instances and posed meshes. It tests
material coverage, shades hits against the live lights and takes a bounded
later bounce from valid history. A sky contribution requires an unobstructed
ray. The field stores directional radiance and first-hit planes. Receivers
test the planes separately before filtering visibility so a floor and wall
cannot average into a diagonal opening. Newly visible cells, light changes
and moving casters get priority. History converges over multiple frames.

| Lighting | Shadow edge in pixels | Maximum sets | Probe updates per frame, steady / burst |
| --- | ---: | ---: | ---: |
| Low | 256 | 12 | 24 / 96 |
| Medium | 384 | 16 | 40 / 144 |
| High | 512 | 24 | 72 / 224 |
| Ultra | 768 | 32 | 128 / 352 |

[Quality changes](../src/engine/render/wgpu/scene_lighting.rs) stage buffers,
targets and shadow depth against device and memory limits. The displayed
world remains active until publication. The scene shares its geometry
between lighting presets. Texture replacement preserves same-world switches
and water overrides. Explicit reloads use the incoming scene.

In a `visual-diagnostics` build, select a view with
`PLACES_VISUAL_DIAGNOSTIC`. Useful [views](../src/engine/render/wgpu/diagnostics.rs)
include `direct`, `indirect`, `validity`, `world-normal` and `ssr`.
`PLACES_CAPTURE` saves a single native frame. `PLACES_CAPTURE_FRAME` selects
the ready frame.


### Pool reflections

With Full reflections and water optics enabled, the renderer can spend its
single half-resolution planar capture on a visible pool below the camera.
[Reflection routing](../src/engine/render/common/reflections.rs) matches
upward-facing ranges of the default pool material to authored water volumes.
The reflected camera clips geometry below the waterline and omits the
reflecting surface. The renderer limits drawing to the projected pool bounds
plus a margin for ripples and filtering. It draws the full capture if a
corner reaches or crosses the camera plane.
The water shader perturbs the projected image with the
existing wave and interaction normals. Refraction still reads the direct
view's opaque colour and depth.

Visible mirrors have priority. Runtime environment probes refresh a face
at a time and supply filtered radiance where a planar capture or screen-space
reflection has no information. Reflections Off disables reflection work.
Capture and filtering require no package records.

### Prepared world installation

The player and editor preview use `Renderer::admit_prepared` to check whether a
prepared world can overlap the displayed one. The returned `AdmittedWorld` owns
the incoming build, assets, geometry and texture plan and borrows the renderer
exclusively. Calling `install_precompiled` consumes it, so another device,
quality setting or load cannot reuse the plan. Staging still accounts for
retiring resources and dynamic geometry before the new world can replace the old one.

During staged installation, workers [filter large colour levels](../src/engine/materials/color.rs)
in parallel rows. Each level completes before the next mip uses it. While a
single large surface or auxiliary texture uploads in strips, the renderer can
prepare one more chain within the existing staging limit. A prop geometry
submission groups up to four slices within 2 MiB and checks the deadline
between slices. The player waits for the texture plan, geometry, required
lighting resources and outstanding GPU writes before play.

The game and editor viewport use Vulkan on Windows and Linux and Metal on
macOS. Windows presents through native Vulkan.
wgpu uses system DXGI for display HDR metadata, not for presentation or D3D12
interop. Set
`PLACES_RENDER_ADAPTER` to a hexadecimal PCI vendor:device pair to pin a unique
compatible Vulkan adapter during diagnostics. `PLACES_VERBOSE=1` reports the
actual backend and PCI IDs. Ordinary rendering does not require ray queries.
The shared WGSL path traverses acceleration structures in storage buffers.
Map compilation requires no rendering device.

The game and HUD supply display-ready colors. On Windows the renderer prefers
an 8-bit BGRA or RGBA surface that copies those values directly. If only an
sRGB surface is available, the final shader decodes the colors once before
the hardware encodes them for display.

The renderer selects a supported present mode when VSync changes and configures
the surface once with the latest physical drawable size before acquisition.
Verbose configuration lines report that mode and the requested frame latency.
The latency hint does not measure the actual number of queued frames.

Native GPU pass timing records on demand for the performance overlay, explicit
native traces, and benchmarks. Closing the last consumer stops issuing queries
and resolving new samples. Already submitted work can retire asynchronously.
With post-processing, the scene pass renders offscreen. The final pass
composites the HUD into the presented image and copies it to the surface.
The renderer creates a surface view only when a pass draws to it.

The [map GPU budget](../src/engine/runtime/resources.rs) covers the displayed
world and staged uploads together. Every platform defaults to 4 GiB. This
admission limit reserves no memory up front and leaves hardware limits in
effect. `PLACES_MAP_GPU_MIB` overrides the default
within 128–8192 MiB. A refused graphics change keeps the current world and
its applied quality active.

Texture preparation uses the shared CPU pool within each memory-bounded batch. Transparent draws
share bindings only across consecutive compatible entries in sorted order.
GPU skinning indexes active pose candidates by mesh and palette checksum
each frame. Sharing still requires an exact palette and albedo match. A
character that loses its match refreshes its own output before drawing.

Visual style and texture filtering are presentation inputs to the renderer.
The authored side is [`PresentationLocks`](../src/engine/level/mod.rs); the
player-facing setting is owned by the game. The engine does not choose between
them; that resolution belongs to the game's settings layer.

### Zombie Horde progression

The [Horde route resolver](../src/engine/level/zombie_horde/routing.rs)
associates the **inside landing** of each entry with a room. On maps with
paid doors it starts at the player spawn and visits closed leaves in ascending
price order. The two sides of a leaf must resolve to distinct, unambiguous
room footprints. A room's first access door enables its routes once fully
open. A shortcut between two reached rooms leaves their routes unchanged.

The player hull treats each designated entry cutout as a solid barrier,
even when the window has no boards. Only player movement uses this barrier.
The route validator checks strike reach for every authored barricade slot.
At the window, the host checks installed boards in sill-to-head order and
releases at most one per swing. The last installed plank must come off before
windup, including a plank above the crouched path. During windup a repair
returns the zombie to attacking. A committed crossing reserves the entire
entry against repairs until landing.

The mannequin's `zombie_window_clamber` supplement uses a 1.36-second
timeline. Windup, rise, crossing and landing take 0.28, 0.34, 0.42 and 0.32
seconds. The controller owns root movement and pauses clip progress at a
blocked landing. Host and guest frames share the same correction for sill
height. Changing the approach speed does not change contact timing.

The native player releases the window and credits the defeat before handing
the original zombie to physics. Up to eight zombie bodies remain for ten
simulation seconds each, including during breaks. The oldest can retire
early to make room for another actor. Quick Test has no solver ownership
for these bodies and retires the defeated actor immediately.

The [Horde economy](../src/engine/entities/horde/rewards.rs) checks the buyer's
balance and the earlier doors before marking a paid door open. Only the
successful transition spends points. The frame stays in place while the
leaf and its collision disappear until reset. If two zombies cannot fit
side by side, zombies with a clear route to the opening go first. The
others keep their paths while they wait for the opening.
NPC hit protection still advances when player regeneration is enabled.
Horde zombies and the reward robot receive no automatic healing.

The host advances each living player's health and each guest's personal
inventory separately. Zombie pursuit considers living guests with recent
positions, the host and the active robot. For a player on a prop, the
planner uses the walking surface below the player to find a nearby clear
approach. Reach and sight still use the player's actual position.
Render admission commits the robot
purchase and starts a 120-second simulation lifetime with 100 rounds.
The [NPC targeting code](../src/engine/entities/npc_pistol.rs) restricts
the companion to visible pursuing zombies. Only a shot spends a round.
Zero rounds, lethal damage or expiration requests physical ownership on
that tick. The host keeps each robot ragdoll for 60 seconds of simulation from
ownership transfer, independently of the next purchase.

The optional `game_mode.zombie_horde.round_delay_seconds` sets the entire
wait from the final defeat to the next spawn attempt. The host keeps the
completed round visible during that interval. Zero permits an attempt on
the defeat tick. An occupied route or a full character budget can delay
admission. Without this field the round advances immediately and the
first attempt follows the usual 1.25-second interval. Round 1 and later
spawns within each round always use that ordinary interval.

With `game_mode.zombie_horde.alternating_waves`, round 1 uses the authored
count, initial HP and base speed. Each subsequent round spends one increase
on health or count. Even rounds add one quarter-heart and odd rounds add one
zombie. At 256 zombies all further increases go to health. Speed independently
uses `base × (1 + min(floor(round / 2), 25) / 25)`. The first double-speed
round is 50. One HP is two quarter-hearts. Whole-HP damage preserves a
half-HP remainder until death. The Horde diagnostic reports remaining
`quarter_hearts` alongside the whole-HP hit threshold. Without this option,
the existing fixed count and authored linear gains and caps apply.

## Validation boundaries

The editor, compiler and player all use the same semantic validator:
[`engine::loader::validate_level`](../src/engine/loader/validation/mod.rs). It
checks the level header, geometry budgets, rooms and walls, props, lights,
doors, triggers, bindings, scripts, water and other authored systems. The editor
adds its own save checks; the compiler adds source-preparation and package
checks; the player adds manifest, dependency and runtime admission checks.

The result is deliberate redundancy: the editor refuses an invalid edit early,
the compiler refuses an invalid source before baking, and the player refuses an
invalid package even if it did not come from this editor.

## Ownership rules

- Engine types should be usable by game, editor and compiler without importing
  their UI or frame loops.
- Feature policy stays with the feature owner. For example, map presentation
  locks are authored data in the engine and resolved by the game; the engine
  stores them but does not overwrite player preferences.
- Shared CPU geometry and illumination kernels belong in the engine when they
  produce the records the renderer and packages consume. The Map Compiler
  chooses and schedules them; the game does not.
- GPU objects stay inside the renderer backend. Package records stay CPU-owned.
- New reverse dependencies from engine to application modules need a clear
  shared-validation reason. The existing trim and representation checks are
  narrow examples, not a general pattern.

## Reference

- Authored scene and presentation locks: [`LevelDef`](../src/engine/level/mod.rs)
- Asset catalog: [`src/engine/assets/mod.rs`](../src/engine/assets/mod.rs)
- Project contract: [`ProjectManifest`](../src/engine/project/mod.rs)
- Package formats: [`src/engine/package/mod.rs`](../src/engine/package/mod.rs)
- Package reader: [`src/engine/package/world.rs`](../src/engine/package/world.rs)
- Discovery and loading: [`LevelManager`](../src/engine/loader/manager.rs)
- Validation: [`src/engine/loader/validation/mod.rs`](../src/engine/loader/validation/mod.rs)
- Renderer facade: [`Renderer`](../src/engine/render/facade.rs)
- Entity runtime: [`src/engine/entities/mod.rs`](../src/engine/entities/mod.rs)

See [ARCHITECTURE.md](ARCHITECTURE.md) for the four-part map and
[MAP_COMPILER.md](MAP_COMPILER.md) for how prepared records are produced.
