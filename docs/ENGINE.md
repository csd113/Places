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

## Loading a place

[`LevelManager`](../src/engine/loader/manager.rs) discovers compiled packages in
the bundled asset folder and the writable user levels folder. Discovery,
importing and loading are separate steps.

[`engine::package::world::open`](../src/engine/package/world.rs) reads a package
in order: manifest, `semantics.json`, semantic checks, dependency checks, then
the selected quality variant. The package manifest tells the reader every entry
it may read and the hash and size of each one. A package that names an unknown
capability or fails a hash is rejected rather than partially loaded.

The package reader returns tokens such as:

- [`LoadedLevel`](../src/engine/loader/mod.rs), containing the validated level,
  resolved materials, fixture sheets and installed entry identity;
- [`CompiledCollision`](../src/engine/package/collision.rs), the static collision
  record the game combines with its live entity world;
- prepared mesh, prop, lighting, lightmap, probe and navigation records under
  [`src/engine/package/`](../src/engine/package/).

No player-time bake happens here. Prepared records are decoded and installed.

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
A reset from any source still ends the frame. The first light change queues
one click per press, even if another input or a simulation tick runs the action.
The player and editor drain these positions with `take_switch_clicks`.
Resetting to spawn preserves clicks from completed actions until that drain.
Replacing the world or restoring a checkpoint discards them.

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
Rapier continues stepping activated bodies so contacts and moving geometry
can wake them. Authored dormancy remains a separate state.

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

### Arched passage shading

The [architecture emitter](../src/engine/render/common/architecture.rs)
uses one elliptical profile for the inner walls and vault. The wall tint
continues through the spring line and blends into the underside tint at the
crown. Static uses the profile normal for global light. The [mesh builder](../src/engine/render/common/mesh.rs)
shares shading normals across coincident lining vertices even when the
lightmap charts differ. Mouths and outer faces keep their hard edges.
The planar facets still define visibility and lightmap sampling.

### Lighting under overhangs

The [lighting bake](../src/engine/lighting/bake.rs) groups a room's air
cells near the ceiling to keep the ambient fill on opposite sides of a
partition separate. A sample under a vault or header can land inside solid
geometry at that height. The lookup then checks below the underside for a
clear path to a nearby air cell and back up to its grid height. It keeps
the original assignment when there is no clear route. The lookup supplies
the fill colour for both surfaces and probes. Direct and bounced light
still use the scene's physical visibility.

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

Visible mirrors have priority. A pool without the active capture uses its
existing baked probe when available, including at Medium reflections.
Other water materials keep their authored reflection source. Off disables
both paths. The live capture requires no additional package records.

### Prepared world installation

The player and editor preview use `Renderer::admit_prepared` to check whether a
prepared world can overlap the displayed one. The returned `AdmittedWorld` owns
the incoming build, assets, geometry and texture plan and borrows the renderer
exclusively. Calling `install_precompiled` consumes it, so another device,
quality setting or load cannot reuse the plan. Staging still accounts for
retiring resources and dynamic geometry before the new world can replace the old one.

The game, editor viewport and headless compiler reflection capture use Vulkan
on Windows and Linux and Metal on macOS. Windows presents through native Vulkan.
wgpu uses system DXGI for display HDR metadata, not for presentation or D3D12
interop. Set
`PLACES_RENDER_ADAPTER` to a hexadecimal PCI vendor:device pair to pin a unique
compatible Vulkan adapter during diagnostics. `PLACES_VERBOSE=1` reports the
actual backend and PCI IDs. Ordinary rendering does not require ray queries.
The compiler's [Full lighting transport](MAP_COMPILER.md) uses a separate
ray-query device by default. CPU scene preparation, chart planning, result
validation and archive work can run alongside a strict GPU solve.

For observed editor builds, Metal and Vulkan Full transport expose the CPU
positions of submitted direct stencils, diffuse batches, water and filter
tiles, and probe batches with validated phase keys. Direct refinement follows
only its selected rows. The observer includes all outstanding diffuse
dispatches and retires them at the existing wait. A submission identifies
work sent to the device, without proving which row is executing or caused an
error. This feedback adds no GPU commands, waits or readbacks.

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

Movable [contact shadows](../src/engine/lighting/contact_shadows.rs) reuse
authored floor samples for exact caster positions within the installed level.
Room surfaces borrow the level data. The renderer reuses a previous visibility
score only for the same immutable transport scene, camera position, frustum
planes and projected footprint. It still ranks the current subjects each frame.
Reloading clears both caches.

Swinging doors interpolate lighting over the whole slab. The
[door renderer](../src/engine/render/common/doors.rs) places the latch-side
samples far enough inward that neither face sweeps through the fixed jamb.
It limits the samples' depth in unusually deep frames. The frame still casts
shadows and the physical leaf uses the original hinge and dimensions.

The world device requests up to the adapter's supported count of lightmap
array layers, bounded by 40 pages × 5 groups × 2 planes. Upload admission
uses the deduplicated physical plane count and page edge. Texture preparation
uses the shared CPU pool within each memory-bounded batch. Transparent draws
share bindings only across consecutive compatible entries in sorted order.
GPU skinning indexes active pose candidates by mesh and palette checksum
each frame. Sharing still requires an exact palette and albedo match. A
character that loses its match refreshes its own output before drawing.

Visual style and texture filtering are presentation inputs to the renderer.
The authored side is [`PresentationLocks`](../src/engine/level/mod.rs); the
player-facing setting is owned by the game. The engine does not choose between
them; that resolution belongs to the game's settings layer.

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
