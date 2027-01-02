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

The [engine tree](REFACTOR_TREE.md#engine) groups authored records and their
Serde defaults by feature in [`level/schema`](../src/engine/level/schema/).
`engine::level` exports the types and keeps one `LevelDef`. Derived data
lives alongside that schema. [Wall slices](../src/engine/level/wall_slices.rs)
describe solid runs around openings, [collider generation](../src/engine/level/colliders.rs)
produces collision shapes and [estimates](../src/engine/level/estimates.rs)
bound geometry work. Runtime [ceiling](../src/engine/level/runtime_collision/ceiling.rs),
[ladder](../src/engine/level/runtime_collision/ladders.rs) and
[water](../src/engine/level/runtime_collision/water.rs) queries use the installed world.

[LevelSurfaces and RoomFloorGrid](../src/engine/level/surfaces.rs) borrow
the level's records or derive cells from them. Both types are available
through `engine::level`. The room lists on `LevelDef` delegate to these
queries. Footprints need positive overlap and keep their authored order.
Point lookups can include the shared boundary of two rooms.

An implicit wall follows the ceiling of the room supporting its base.
Within that storey, a containing closed room takes precedence over a roof
touching the wall footprint. A corner can continue the contact by one
wall thickness. Open rooms supply the eave height. A suspended or embedded
base without a matching storey retains the footprint fallback. An explicit
height is always relative to the wall base. Trim and end faces use the
wall's storey without changing general point queries.

Collision, picking and attachment searches use the maximum at the endpoints
of each span and any ridge inside the thickness. The public callback form
estimates that maximum for callers without level data. Rendering follows
the actual roof on each face. Only matching rigid frames can share rectangular cells.
The [contact tree](../src/engine/render/cpu/geometry/contact.rs) subtracts sloped
wall volumes and arch facets before batching. A later overlapping finish
wins on a shared face. At a crossing, the first group of collinear
sections owns the cap. Reveals between roofs follow both planes across
the full wall thickness. Floors and ceilings are clipped against the same
solids after merging coplanar cells. Within each material grid, adjoining
pieces share the same cuts along their common edges. When two cuts
round differently, the grid reuses one position only if the corners
coincide within the contact tolerance and their edges overlap. Cuts at
prism corners use the original footprint coordinates, including those of
round columns.

Wall emission records the upper edges of vertical faces after resolving
openings, finish runs and contact cuts. A longer ceiling edge splits at
the endpoints of those wall edges on the same line. Each new vertex
takes the exact wall position and interpolates its UV and tint on the
ceiling. This gives the opaque and receiver passes the same continuous
boundary without covering openings or extending a wall into a gap.
Flat ceilings keep the 1 mm wall cap fit tolerance. A sloping roof keeps
its true plane. If rounding at a cut would reverse a triangle, the renderer
tries another corner of the clipped polygon as the fan origin. The boundary
and its UVs stay fixed.

The geometry estimate counts each wall's profile spans, including lintel
facets, and the floor and ceiling strips a partition can create. It
allows for extra triangles at shared edge cuts and budgets face splits
where solid spans overlap in three dimensions.
A partition that fits through a doorway or clears the wall on another
storey adds no crossing cost. The estimate counts a shared cut once and
keeps each section's own face allowance. It can stop counting crossings
as soon as the level exceeds the geometry limit.

Opening sills are relative to the wall's absolute base. The Tall Guest
checks the resulting clear interval at the actual crossing for bow staging.
Sound paths sample the centre of each unglazed through opening, up to 1.2 m
above its sill. Both samples follow the arch or roof at that point. Live
door leaves still obstruct sound, and only a swept pose can admit passage.

An arc wall's radius and signed sweep locate the endpoints of each straight
segment. Adjacent segments share their inside, outside and centreline
positions. An omitted base Y still samples the floor under the middle
angle at the authored radius. Segment count does not move that anchor.
The roof height at each centreline endpoint applies to both faces.
Their vertical texture coordinates share the first endpoint's height.
A full ring closes on the first position and keeps the final texture
phase. Trim follows the chords and checks their endpoint heights.
Collision starts with four strips per chord. For a wide angular sweep
the engine bisects those strips down to two degrees or less, within
512 boxes per arc. The strips interpolate along the straight segment.
Each box encloses both triangles of the graded cap over its strip.
A diagonal box can still extend beyond the face.

A freestanding archway uses its absolute base Y, otherwise the centre
floor or zero when no floor supports the centre. The piers and curved
soffit share that base. An exposed cap uses the block's world plan.
Archways and arc walls omit only the part of the cap that meets a
flat roof within the piece's flush tolerance. An open eave supplies
height without covering the cap. Collision closes an archway header
at the spring line, below the visible crown.

Rectangular openings retain the endpoint ceiling clamp. A cut can shrink
or disappear even when a taller ridge crosses its centre. The level query
checks the surviving cut across all roof spans. Glass and its optional
physical blocker keep the authored extents on previously accepted levels.
Any solid under a partial opening stops at the lower of the sill and roof.

Level geometry supplies raw decal corners in the authored frame or at an
explicit rotation. The rendering facade retains both corner functions.
On a prepared snapshot, `LevelSurfaces::decal_receiver` composes the grid
rotation and resolves the four corners on their actual floor or ceiling.
The receiver check permits a height spread up to 0.05 m and excludes
sloped ceilings. Only presentation and picking add the normal offset.

Floor grids retain distinct height boundaries, including ones close to
tile cuts. Adjacent cells determine the exposed height on each side.
A same-storey seam has one owner and no skirt where both tops agree.
Outer steps return to the room base. Slab backing is separate. Collision
rims use the same room on both sides of each internal edge, so a global
region on stacked floors produces blockers on each storey. Local cuts
stay in the bands they affect. A uniform rim can share one box along
its length. Slope and belt transitions retain their separate samples.

The level selects a flight's carrier by positive overlap. It prefers a
supported centre but can use an end when the centre lies outside a room.
Within one family the later ordinary footprint owns the overlap. Exposed
parts keep their original slope or tread positions. The mesh replaces the
carrier top there and compares each side and landing against changing
neighbours. Void landings can stay open. Freestanding escalators keep a
separate lane above the floor.

For player movement and clamber checks, the collision sweep supplies its
full path and body radius. The [floor model](../src/engine/level/runtime_collision.rs)
skips distant flights before resolving overlaps. It keeps the entire
footprint of each candidate so only real edges can block movement.
The hull can stand on a narrow patch even if its centre misses it.
The supporting surface also supplies traction.

Ramp tops and stair treads use their authored finish or the level floor
default for rendering, traction, contact friction and impact identity.
Acoustics tries the room finish before the level default. A floor patch
on the underlying carrier changes neither choice. Ramp edges and stair
risers and sides keep their own references.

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
independent catalog images and selected embedded atlases. Up to four workers
decode images. When all pool workers can participate, the queue can hold
three images per worker to balance large and small jobs. Each batch still
fits within 64 MiB of decoded RGBA8. Larger images use the ordinary checked decoder individually.
Shared GLB atlases reuse decoded pixels by encoded SHA-256. The loader applies
results in model order and the renderer retains ownership of GPU uploads.
Movable props use the same batches before rigid bounds are resolved. Body
insertion and validation still follow authored order.

When the texture ceiling changes, the renderer stages images for the
current players and other runtime characters at the new size too. If a
character joins, leaves or changes its texture after texture planning and
before the switch, the current world stays active.
The [uploaded characters](../src/engine/render/wgpu/character.rs) track
the runtime revision of their own scene. Each new visit can start at the
same revision as an earlier visit. Spawning, replacing or removing an actor
refreshes its GPU bindings. Moving it updates the pose and bounds.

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

### Worn surface materials

Each worn finish has its own catalog ID ending in `_damaged_1`. Its
colour sheet ends in `-damaged-1.webp`. The level stores the chosen
material ID, so a clean surface and a worn one can share the same room.
A coloured material can reuse another finish's sheet with its own tint.
For example, `backrooms:carpet_olive_clean_01` uses dry carpet while
`backrooms:carpet_olive_01` keeps the damp pile.

Keep the repeat, tile alignment, opacity, reflection settings,
[ground friction](../assets/gameplay.json) and acoustic tags of the base
finish. Where damage changes the relief, the normal map follows the same
cut lines. In tangent space, increasing V runs down the image. For relief from a
height map, use the negative height slope in each texture direction.
A worn arcade carpet also has a matching UV response mask so exposed
backing stays dark under ultraviolet light. Group wear masks by surface type
in the layered GIMP sources.

The [ribbed glass check](../src/engine/level/schema/walls.rs) recognizes both
forms of the window pane. The editor's frosting control and the
[refraction pass](../src/engine/render/wgpu/refraction.rs) use it for
the same optical profile. [Reflection routing](../src/engine/render/cpu/reflections.rs)
recognizes either pool water finish on an actual water range.

### Beach assets

[Beach](../assets/environments/beach/) keeps the sand, grass, rock,
foam and both water colours on four-metre repeats. Both water finishes
sample the same ripple sheet. The water volume supplies depth attenuation.
Architecture and vegetation share fitted colour atlases. The
[shared mesh upload](../src/engine/render/wgpu/props/staged.rs) keeps
the vertex colours and alpha. The instance shader multiplies the RGB by
the placement tint. Keep the paint bands and trim in the source colours.
The town arches, terraces and shoreline pieces retain their placement
bounds. Provide walking support and collision for decorative pieces in
the editor.

The crab, fish and gull live under `assets/entities/beach_*`. Their
existing rigs play the authored clips in place. Keep the skinned mesh,
bind transforms and clip targets together when editing the source scenes.
Keep the layered surface artwork and static prop sources with them.

### Frutiger Aero assets

[Frutiger Aero](../assets/environments/frutiger_aero/) uses a 2.4 m
repeat for the opal panels and aqua tile. The joints are 1.2 m and
0.6 m apart respectively. Keep the matching tangent normals registered
to the colour sheets. The glass canopy and partition use blended panes.
The planter uses cutout leaves. The banners, kiosk and five decals share
upright botanical lettering and emblems. The light pod, ring and soffit
carry their own emissive lens artwork.
The distant office glazing uses a low emissive factor on the fitted
cloud reflections. The turf follows the slopes of the green backdrop.

The closed and open double doors are separate placements. At unit scale
the open frame sits 0.503 m behind its pivot. To align the frames, move
the open prop 0.503 m along local +Z from the closed prop's origin. Rotate
and scale that offset with the prop and keep clearance for the open leaves.

[Blender scenes and GIMP layers](../assets/references/environments/frutiger_aero/)
preserve the fitted prints, lens sheets and material sources. The
[desktop asset policy](../release/desktop-assets.json) stores repeated
palettes and atlases once per installation.

### Laboratory assets

The [Laboratory catalog](../assets/catalog.json) resolves `laboratory:` IDs
under [the environment folder](../assets/environments/laboratory/). Keep editable
Blender source filenames aligned with the GLB filenames. Each prop uses a
256 × 256 embedded WebP colour atlas. The
[source credits](../THIRD_PARTY_LICENSES.txt) list the CC0 models and surface
maps. Keep the pivot at the centre of the base and measure the entire model
when setting catalog bounds. The two-channel oscilloscope uses
`laboratory:terminal` and includes both probes in its footprint.

The wall and ceiling share a 2048 × 2048 ceramic sheet with two rectangular
panels per two-metre repeat. The floor colour and OpenGL normal share a
one-metre repeat and the same 2048 × 2048 crop. These sheets, the diffuser
and the decals use lossless WebP. The [quality presets](../src/engine/quality.rs)
cap surface edges at 1024 pixels through High and 2048 pixels on Ultra.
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
importing and loading are separate steps. A folder or
[ZIP import](../src/engine/loader/map_zip.rs) refreshes the catalog once
after the batch. Each candidate still goes through staging, validation
and a live conflict check under the installation lock. A failed entry
does not undo earlier successful installations.

`LevelManager::menu_cards` shares successful metadata checks by path for
one Explore submission. The identity covers the manifest and complete project
index, including thumbnail hashes. A thumbnail miss still validates the
selected member's image. The game checks file stamps before showing cards.

The [package reader](../src/engine/package/world.rs) checks the manifest,
bounded semantics, capabilities, catalog provenance and installed dependencies.
For Play, `PlayInputs` owns the selected archive and project index through
admission and record decoding. Both expected digests must agree with each
verified payload. A `PackageRevision` binds that data to the opened file and
its current name. A repeat visit still has to validate the inputs.

On Unix, admission can retain up to 64 MiB of verified loose model, audio and
texture bytes when the [CPU budget](#graphics-budgets-and-residency) allows.
The loader checks the names, resolved paths and file identities again. Under
pressure it uses ordinary checked reads. Reservations for small successive
growth share precharged capacity. A request near the ceiling can still try
its exact size before allocating.

### Prepared package records

The [CPU reader](../src/engine/package/world/prepared.rs) serves Play,
compiler validation, currentness checks and prepared reuse. It verifies
bounded, hashed mesh, prop, collision and navigation records and reconstructs
shared prop streams. The reader checks for cancellation and reserves space
before decoding. Inspection can release mesh data before reading props. Play
keeps the decoded world for installation together with the validated
[`LoadedLevel`](../src/engine/loader/mod.rs) and resolved materials.
A private validated grid passes from navigation decoding to its runtime
constructor. Other inputs still go through the checked constructor. The
record and material workers share cancellation and preserve the first
failure while joining both branches.

When a [preparation checkpoint](../src/engine/diagnostics/progress.rs)
stops work, it notifies the active progress reporter. The
[compiler](MAP_COMPILER.md#command-line-contract) uses that notification to
distinguish an interruption from a request that arrived after completion.

Play checks doors and routes against the installed static geometry after
placing travellers. The [floor model](../src/engine/level/runtime_collision.rs)
binds deck tops and escalator lanes before sampling. Players, agents and
rigid items use the same decoded support. Agents additionally have the
landing surfaces needed for cabin navigation.

Each map contains one neutral world. Vertex colour carries the authored
tint and alpha. The mesh and props carry neither illumination nor addresses
into a lighting texture. Geometry, material coverage and the current pose
supply visibility at runtime. The editor can [recover source files](MAP_COMPILER.md#project-builds-and-exports)
from complete, source-bearing project packages built for the current Places
version. Recovery checks exact source names and contents, including scripts,
mode copies and thumbnails. A compiled single-level package has no editable
source set.

## Runtime systems

Both native UIs use [`render::text`](../src/engine/render/text.rs) to
measure, fit and wrap bitmap text at the same glyph scale. Those functions
need no renderer instance.

The **entity runtime** under [`src/engine/entities/`](../src/engine/entities/)
owns components and the map-driven event vocabulary. Doors, lights, elevators,
timers, sequences, triggers, spawns and interactions are authored data; the
engine executes them. The game supplies the player and decides when a session
starts or ends.

[`EntityWorld`](../src/engine/entities/mod.rs) owns handles, queues and
persistent state. [Installation](../src/engine/entities/install.rs),
[interaction](../src/engine/entities/interaction.rs), [commands](../src/engine/entities/commands.rs),
[actions](../src/engine/entities/actions.rs), [simulation](../src/engine/entities/simulation.rs)
and [frame generation](../src/engine/entities/frames.rs) operate on that same
world. [Route playback](../src/engine/entities/routes.rs) advances an actor’s
route state. The renderer receives [scene and pose records](../src/engine/scene.rs)
from the frame builder. Callers can still use the explicit [`engine::entity` exports](../src/engine/mod.rs).

AI keeps [authored definitions](../src/engine/ai/definition.rs) separate
from [agent memory](../src/engine/ai/agent.rs) and [decisions](../src/engine/ai/decisions.rs).
The [physics world](../src/engine/physics/world.rs) coordinates admission,
checkpoint restoration, reset and stepping through its [private modules](../src/engine/physics/world/).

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

For a player wave, the [character animator](../src/engine/render/cpu/character/pose.rs)
samples locomotion first, then blends in `upper_arm.R`, `forearm.R` and
`hand.R` rotations from `Waving_Both_Arms`. Ordinary one-shots still sample the
whole clip. The player wave can advance independently of a stopped gait.

The [R2 hand layer](../src/engine/render/cpu/character/hands.rs) samples
the installed [finger masks](../assets/entities/mannequin/README.md#action-mapping)
through the same clip tracks as the body. It builds a draw palette from
the current pose. The body palette continues to drive socket queries,
pickup distances, hit tests, pose history and ragdoll transfer. Each hand
blends from its last displayed sample when an action changes or restarts.
Physical ragdolls bypass the layer.

A press keeps the original interaction point in world space. For a moving
door, the [hit query](../src/engine/interact.rs) also identifies the leaf
within the mechanism. The player stores the contact in that leaf’s frame
and follows its live transform. A cabinet uses its [pull bar and lever](../src/engine/mechanisms/electrical_panel.rs)
in their respective pivot frames. Looking away fades the reach. The hand
does not rotate a door or provide a second interaction ray.

A player reaches from the animated shoulder to a displayed prop, including
an interpolated replica. The [mesh section](../src/engine/render/cpu/dynamic/grip.rs)
is measured once per picked mesh. Width, depth and shape determine the
grip and whether both hands are needed. For a physics pickup,
[`ItemWorld::held_grip`](../src/engine/physics/hold.rs) exposes the solver’s
target rotation relative to the view. The renderer chooses the faces in
that settled frame, even for a box picked up upside down. While it turns,
the palms approach from those sides and clear the moving corners. Once
aligned, the hands follow the faces in prop space. Round handles follow the shaft,
while a ball can roll under the palms. A two-link solve can extend the
drawn segments for a hold beyond the rig’s reach. For an authored actor,
the game or editor first resolves the real item or tool against the
keyed socket. R2 hand sockets select the grip faces using the authored
rotation in the settled carry frame. Joining during the lift or looking
at a bevelled load from a different angle leaves that choice unchanged.
The renderer finishes the hand fit at character publication, after those
contacts are known.

The first-person world pass hides the entire local mannequin. A carried
prop stays at its physical pose in front of the camera. Only the separate
[tool pass](../src/engine/render/wgpu/renderer/tool_view.rs) can draw the mannequin’s
[arm ranges](../src/engine/render/wgpu/character/arms.rs) for an equipped
weapon, including the support hand during reload. It uses private depth
and the installed rigid arm when the skin is unavailable.
Visible bodies use the same skin in the world. Player tool parts and
remote actor tool projections stay out of impact tests
and gameplay flashlight visibility queries. An attached
replica reuses the prop mesh and keeps a separate display transform
only while carried. Local damage queries still read its physical pose.
A retired assembly stays hidden until custody ends or the guest leaves.

The [sound catalogue](../src/engine/audio/catalog.rs) checks file paths,
cue references, sizes and gains. The mixer bounds decoded storage and
active voices. `rms_amplitude` describes the actual loudest take by RMS.
An optional `hearing_rms` retains a cue's gameplay reference when the
recording changes. Presentation-only actions add no hearing stimulus.
See the [interaction cue list](../assets/audio/README.md#player-interactions)
and run `python3 assets/inspection/audio.py --check` after audio edits.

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

A fitted pickup in [gameplay.json](../assets/gameplay.json) can carry
`pickup_shape.ballast`. Its `fraction` reserves part of the existing mass
for a point at `position` in model-origin metres. The fraction must be
strictly between zero and one. The [item solver](../src/engine/physics/collision.rs)
scales the position with the model, checks that it lies inside the fitted
shape and combines the two masses and their moments of inertia. Water
continues to use the full hull and its specified displacement.

The duck places 39 g of its 65 g at `[0, 0.010, -0.020]` so a gentle
release can settle upright. The installed fit applies in Test and Play to
pickups with either stock shape. Custom colliders keep their own balance.
Ballast stays in the installed profile and is never written to level files.

[Character profiles](../src/engine/physics/ragdoll/profile.rs) describe which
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

### Renderer ownership

The game and editor use the [`Renderer` facade](../src/engine/render/facade.rs).
The [CPU modules](../src/engine/render/cpu/mod.rs) prepare geometry, materials,
camera data, visibility and poses without a GPU. The compiler and viewport
share [level preparation](../src/engine/render/cpu/level_build.rs).
[Static geometry](../src/engine/render/cpu/geometry.rs) fixes the emission order.
[Wall layout](../src/engine/render/cpu/geometry/walls.rs) resolves coincident
walls and material runs. The [face emitter](../src/engine/render/cpu/geometry/walls/emit.rs)
clips reveals and caps before [ceilings](../src/engine/render/cpu/geometry/floors.rs)
use the final wall tops. [Architecture](../src/engine/render/cpu/geometry/architecture.rs)
dispatches curved walls, flights, passages and trim.

[`WgpuRenderer`](../src/engine/render/wgpu/renderer.rs) owns the device and
scene resources. Follow `render_scene` from
[moving geometry](../src/engine/render/wgpu/renderer/dynamic.rs) through
[lighting](../src/engine/render/wgpu/renderer/scene_lighting.rs),
[reflection captures](../src/engine/render/wgpu/renderer/captures.rs) and
[main-view passes](../src/engine/render/wgpu/renderer/passes.rs).
The [world pipeline](../src/engine/render/wgpu/world.rs) encodes opaque and
cutout draws before transparency. Its children own
[bindings](../src/engine/render/wgpu/world/bindings.rs),
[shader variants](../src/engine/render/wgpu/world/pipelines.rs),
[visibility](../src/engine/render/wgpu/world/visibility.rs) and
[draw encoding](../src/engine/render/wgpu/world/draw.rs).
[Postprocessing](../src/engine/render/wgpu/postprocess.rs) owns the display
targets, [SMAA](../src/engine/render/wgpu/postprocess/smaa.rs) and native
presentation and bloom probes.

The [mesh packer](../src/engine/render/cpu/mesh.rs) rebases whole
triangles into buffers with 65,536 local vertex slots. A repeated corner
can still use slot 65,535 in a full buffer. The world and both decal
upload paths share this rule. A stored PMW1 vertex takes 64 bytes. The
runtime world stream adds one water value for a 68-byte stride. Skinning
writes just position and normal in that stream.

### Room acoustics and playback

The player and Test Map install an
[acoustic scene](../src/engine/audio/acoustics.rs) with
`AcousticScene::for_playback`. The highest supporting floor cell below a
point and the local roof determine its room. This keeps an immersed listener
in the pool hall and separates vertically overlapping storeys. A room can
select its own ambient recording and score. These choices use physical
ownership even where adjacent reverberation blends. Guest visibility uses
`for_visibility` with the same static blockers and its own hearing rules.

For a new visit the player [prepares playback](../src/game/app/audio_runtime.rs)
on the loading worker. It binds the checked recordings and static scene
only after commit, with the current listener. The device stays with the
player. A reset within that world retains static acoustics and clips, clears
old voices, cues and reverberation, and refreshes moving obstacles.

[Room estimates](../src/engine/audio/acoustics/rooms.rs) use clipped wall
slices, roof profile, floor finishes, curved segments and tunnel linings.
Subsamples on each floor cell count the highest exposed water in place of
the covered floor. Tagged cloth and furnishings contribute an estimate of
exposed area without adding collision. Explicit `acoustic_materials`
override installed surface tags, followed by the existing material-name
defaults. The catalog distinguishes `acoustic:ceramic`, `acoustic:plaster`,
`acoustic:cloth` and `acoustic:furniture`. Optical gloss and water attenuation
have no acoustic meaning.

Low, middle and high absorption contribute to equivalent absorption area.
Decay in seconds is 0.161 times enclosed volume times `decay_scale`, divided
by that area plus opening leakage, bounded to 0.12–3 seconds. Default wet
level is 0.18 and default scale is 1. An open ceiling has zero return.
An arched passage uses its own cross-section and two open mouths. Horizontal
obstruction probes and the local roof provide early reflection distances.

The [connection cache](../src/engine/audio/acoustics/openings.rs) admits up
to 16 links per room and 512 overall through actual openings and clear seams.
Door leaf coverage changes leakage and the response near the aperture. Direct
transmission and filtering use physical barriers. For obstructed sound the
engine checks one candidate through at most two openings and admits it only
when every segment is clear. Geometry stays on the game thread. The mixer
tracks up to 64 voices, revisits at most eight dirty paths per 20 ms tick
and limits stale path use to 150 ms.

The [native output](../src/engine/audio/native.rs) applies Effects, Ambient
and Prop Sound upstream of the [room effect](../src/engine/audio/dsp.rs).
Three early taps and four feedback lines crossfade between fixed delay
positions over 64 ms. Wet level and damping ease over 180 ms. The dry
stereo score joins the processed world before a single Master, Mute and
pause ramp. Capture reads that final mix. A world epoch clears delayed
samples and transport state on reset or travel.

[`LevelAudio`](../src/engine/audio/installed.rs) resolves only the installed
roles selected by room and water records. One [sound library](../assets/audio/README.md)
accounts for unique sample buffers. The game thread prepares selected clips
and swaps the packed score under the SDL stream lock, then releases retired
storage outside the callback. No file reads, geometry queries or buffer
allocation are needed by the callback. An absent audio device permits
silent play and still requires valid selected content.

### Actor lifecycle and route ownership

The [entity world](../src/engine/entities/lifecycle.rs) reserves each placed
actor's identity and stores its initial pose and component definitions.
An inactive placement still resolves as an authoring target. Live queries,
simulation and interactions skip it. Withdrawal cancels work owned by the
actor, clears volume contacts, stops its audio and releases its components,
AI and route cursor. Activation constructs fresh state in the same slot.
Requesting the current membership twice has no effect.

The [character scene](../src/engine/render/cpu/character/scene.rs) reserves
capacity and decoded assets for dormant placements. Only live characters
enter animation, skinning, lighting and draw passes. A new lifetime gets
a fresh animator and render identity. A graphics rebuild carries membership
and playback forward, including actors first activated during play.

[Routes](../src/engine/entities/routes.rs) share immutable ordered steps. Each live
instance supplies its own origin, navigation body, pose, step clock and
pause state. A spawn point can supply the default path. Reassignment replaces
the cursor, and despawning releases it. AI and route movement are mutually
exclusive.

A scoped reset cancels queued work, sequence runs, one-shot and cooldown
state for the selected owners. It restores their authored state, including
timer settings, interaction prompts, doors and switched lights. It leaves
the player, other owners and the Luau VM running. See the
[scripting examples](EDITOR.md#scripted-encounters) for local state.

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

### Surface finishes

A [material reference](../src/engine/level/mod.rs) pairs an installed
material ID with an optional shine coefficient. Zero is an explicit matte
finish, one is the glossiest, and an omitted value inherits. An explicit
material starts from that material's own finish even if the ID is the
same as the parent. With no material override, a child can still set
its own shine. These rules apply to side and end faces, treads and
risers, exposed ramp edges, rails and posts, caps and arch reveals.
The loader and editor require finite shine values in the closed range
from zero to one. Surface materials also supply the acoustic identity
used for room absorption and transmission.

### Character movement and visibility

The [character](../src/engine/render/cpu/character.rs) keeps its animator
state across frames. [Rig construction](../src/engine/render/cpu/character/rig.rs)
prepares joint order and rest transforms. [Clip playback](../src/engine/render/cpu/character/clips.rs)
samples local poses and morphs. [Pose cues](../src/engine/render/cpu/character/cues.rs)
control explicit playback, gestures and gaze. The
[GPU character set](../src/engine/render/wgpu/character.rs) uses the resulting
palettes and maintains [view-dependent blend order](../src/engine/render/wgpu/character/transparency.rs).

The [leg solver](../src/engine/entities/tall_guest/terrain.rs) reuses a
support window over the full correction range. It evaluates the original
sole samples against candidates in world order, including moving decks.
The [animator](../src/engine/render/cpu/character/pose.rs) recomposes the
affected descendants after each edit and computes the skin and normal
palettes together at the end. A rejected movement can recover the accepted
collision vertices and bounds from the matching trial. Other checkpoint
restores reconstruct the geometry. [Steering](../src/engine/ai/movement.rs)
can discard a blocked horizontal probe before sampling the surface. The
height-aware sweep and escape from existing overlap still apply.

[Pose refits](../src/engine/render/wgpu/posed_topology.rs) share work only
for bit-identical bind positions, joint indices and weights. The renderer
expands the transformed points back to mesh order before using the original
triangles and ambient samples. Large sets of changed actors refit in the
bounded worker pool with independent output ranges.

### Directed walls

A level may contain [straight runs](../src/engine/level/wall_segment.rs)
in `wall_segments` alongside rectangular `walls`. Start and end are world
XZ points on the centreline. The frame derives a unit tangent, its
perpendicular and half the thickness. Left and right face the corresponding
sides when looking along the run. Reversal exchanges the left and right
finishes and both end caps, including shine. The editor keeps axis walls
with openings in the rectangular collection.

The [surface resolver](../src/engine/level/surfaces/segment.rs) follows the
storey, room boundaries and roof changes along the wall. Geometry and trim
clip contact faces at joins. Mounts check the full footprint on the chosen
side. Broad-phase bounds enclose the wall. Sweeps, sight lines, collisions
and [navigation inputs](MAP_COMPILER.md#directed-wall-collision) retain
its true orientation.

### Arched passage shading

The [passage emitter](../src/engine/render/cpu/geometry/architecture/passages.rs)
uses one elliptical profile for the inner walls and vault. The wall tint
continues through the spring line and blends into the underside tint at the
crown. The [mesh builder](../src/engine/render/cpu/mesh.rs) joins
shading normals across coincident lining vertices. Mouths and outer faces
keep hard edges. The planar facets define visibility.

### Real-time lighting

[Fixture placement](../src/engine/lighting/placement.rs) resolves the model
pivot and mount height for drawing, shared model matching and editor picking.
Wall housings follow authored yaw. Ceiling housings use the quarter turn.
[Sources](../src/engine/lighting/sources.rs) resolve fixture profiles,
prop emitters, attached lights, flashlights and global illuminators. Power
belongs to the gameplay controller. One switch can control several
apertures. A scripted caustics change can affect water alone. Visible
emission and light reaching another surface are separate material inputs.

The [renderer](../src/engine/render/wgpu/lighting/mod.rs) uploads contiguous
runs of changed light records and shadow cameras. The view and world
[light lists](../src/engine/render/wgpu/lighting/records.rs) track local
source slots, reach, aperture extent and downward coverage. The view also
includes water and ultraviolet contributions. Changes to colour or beam
direction alone can reuse the lists when the same sources still cover
the same cells. Dispatches cover only the words in use. Global sources
apply across cells even when there are no local sources. Shadow
depth uses the current caster geometry, including moving door leaves.
The view grid tests the horizontal radius and vertical reach of ceiling
lights separately. The probe light grid stays fixed on axes where the
level fits. It evaluates up to four trailing attachments directly and
includes larger groups in the grid. Hits outside the grid test every
applicable source.

The [interior door](../src/engine/render/cpu/doors.rs) extends each
recessed panel into the rails and stiles. If two panels cannot fit, a
solid centre fills the leaf. The same closed joints block camera rays,
shadow rays and indirect light.

The [shadow cache](../src/engine/lighting/shadows.rs) assigns six depth
layers to a full set. A light's reach and the available space determine
its sampling pitch. When full sets exceed capacity, local lights with
the shortest reach use half-size faces first. A compact set packs four
faces into one layer and two into the next. Each layer belongs to one
light. The view affects which lights get space under pressure.

The cache tracks dirty faces and the union of previous and current caster
bounds on each face. The renderer projects those bounds into the tile and
limits both the depth clear and the draw to the affected pixels, including
a guard for rounding. Missing coverage or a changed projection requires
a full redraw of the affected faces. The scheduler charges each face for
attachment work and the area it redraws. The number of camera slots
remains bounded by the layer count. A switched-off source can keep spare
depth and still receives invalidations. For local lights, direct shading
and probe lighting fall back to geometry on pending faces while keeping
the other faces readable. Directional cascades publish together.

The [atlas pass](../src/engine/render/wgpu/lighting/shadows.rs) draws
consecutive tiles of a layer together. Each tile sets its own viewport,
scissor and aligned camera offset. Opaque casters use a vertex-only
pipeline after the instance opacity test. Cutouts and blended materials
keep fragment coverage. Perspective lights and flashlights can cull a
caster behind a fully covering opaque architectural triangle that casts
shadows. The test reserves space for slope bias and uses the tile's
actual texel pitch. Directional views skip this test.

When all requested projections are resident and clean, camera motion
can reuse their assignments until a directional projection moves.
The [handheld depth target](../src/engine/render/wgpu/flashlight.rs)
retains its image across frames with the same projection, resolution,
coverage sampling and scene. Both handheld beams check previous and
current caster bounds against their own frusta. Actors visible only to
a flashlight affect those beams alone. Probes sample the peer beam's
atlas layer when resident. Its ray fallback omits shadow-only actors,
so changes to their coverage and transitions to or from that fallback
refresh radiance inside the peer cone with the usual bounce margins.
The local beam's dedicated depth target is used for direct lighting only.
Newly drawable casters invalidate depth on publication, and missing motion
history forces a refresh.

[Shadow sampling](../src/engine/render/wgpu/lighting/emitter.wgsl) projects
the receiver plane into the light's depth map. The four central taps
compare the plane at each texel centre. The wider direct-light filter
uses source extent and blocker separation to soften distant silhouettes
while keeping contacts sharp. If all four central taps see a blocker
but depth smoothing would transmit light at a contact, the
[direct pass](../src/engine/render/wgpu/lighting/direct.wgsl) checks the
segment against live geometry. A confirmed blocker removes only the
smoothed centre contribution. The wider filter still resolves the
penumbra. Below Maximum, complete, clean local shadow maps let the
renderer remove that centre contribution directly. A switched-off local
fixture needs no atlas slot when its visible, ultraviolet and focused
water contributions are all zero. This optimization applies to
opaque architecture in the main view and reflection captures, and to
translucent architecture in the main view. These shaders reject lights
behind either the geometric or material normal before calculating aperture
falloff. Weak lamps on rough finishes can use a smaller penumbra.
Those receivers keep all four contact depths. Ultraviolet lamps and
lights focusing through water retain the full search. These shaders
require receiver storage and no per-body exclusions. Other emitters,
dirty faces and models retain the live check. Ambient contact occlusion
modulates only the indirect share of an opaque pixel.

The [shadow history](../src/engine/render/wgpu/lighting/receiver_history.rs)
can use spare GPU memory after the scene targets fit. A stationary view
fills interleaved rows over sixteen frames. Shadow and diffuse histories
use the smaller of the device's negotiated storage binding and buffer
limits, subject to the remaining scene budget. A missing history leaves
the corresponding live lookup available. Each record holds an exact
position, a cardinal normal and two masks for the first 64 local lights. The
[classifier](../src/engine/render/wgpu/lighting/shadow_classify.wgsl)
reads the same cluster lists and projection as the direct pass. It can
rule out a lamp or certify full visibility using the live filter.
A soft edge, a contact correction, a nonresident face or a face being
redrawn still needs the live path. A stationary, unenclosed point light
attached to an actor can use an exact pixel match once its full cube is
resident. Moving attachments, cabin lights and beams use live depth.
Changes to the light list, shadow projection, atlas assignment or set of
volatile faces retire old masks. Colour and intensity changes alone can
preserve visibility while the probe pass updates radiance. Reflected
images still track the lamp colours and power.
Camera motion suspends temporal reuse. The main eye keeps separate
records for opaque and translucent receivers. Only opaque receivers
use this history in a planar capture.

During camera motion the main view can classify one point per 4 × 4
block in the current frame. One blocker search per eligible lamp
supplies masks for radii of 1.8, 5 and 10.5 cm.
The lamp's search footprint and luminous extent must cover the chosen
radius with a 5 mm margin. A fragment uses the smallest radius that
contains it and must lie within 0.2 mm of the same cardinal plane.
Small shadow footprints, moving shadow faces and mixed depths keep
per-fragment filtering. Opaque colour shaders with a matching receiver
pass read its exact geometric normal and packed material normal at full
resolution. The selected water sheet can read its authored normal from
its own receiver pass before adding the current wave and ripple slopes.
Other translucent layers evaluate their own normals.

The [direct shader](../src/engine/render/wgpu/lighting/direct.wgsl)
adds contributions in light order to a single total per fragment.
It runs the wider penumbra filter where required, even when the
classifier can resolve other lamps at the same point.

[Diffuse transport](../src/engine/lighting/indirect.rs) places two grids at
fixed world-space pitches. The [allocation plan](../src/engine/render/wgpu/lighting/plan.rs)
and the live field use the same grid dimensions and bounds. A recessed
floor can extend the vertical span of either grid within its quality
budget. Axes that fit stay anchored. On longer axes a toroidal window
moves with the camera. Sampling fades at its moving edge before slots
wrap. The two grids share a texture, with world-cell tags guarding each
read.

Simple and Balanced keep Full's grid coverage and 1.35 m near pitch.
The [fine sampler](../src/engine/lighting/probe_sampling.wgsl) uses the same
weights for visibility requests and radiance in compute and fragment paths.
Simple interpolates a tetrahedron inside each cell, with up to four contributing
corners. Balanced and Full use that same filter on local receivers,
including small static props, water and reflection captures. Primary structural
surfaces on these tiers smoothly drop very small trilinear weights.
Maximum keeps the full interpolation and uses a finer 1.05 m near pitch.
Missing support can still invoke the outer grid and a wider search through
verified paths.

The field finds recesses using the [structural floor patches](../src/engine/level/runtime_collision/physics.rs)
that remain after overlapping surfaces are clipped. Below a room's
nominal floor, a site must lie above the rendered floor of that room at
the site's horizontal position and clear the fixed solids. The
[room query](../src/engine/level/runtime_collision.rs) follows ramps,
individual stair treads and floor regions. The GPU still rejects embedded
sites and checks each receiver's path. A nearby visible site can supply
fine support without a wider search. The separate light grid keeps its
nominal room bounds.

Before the first frame, the renderer primes the visible cells and two
cells of neighbouring support in bounded batches. Cells outside this region
converge through the ordinary update queue.

The [ray hierarchy](../src/engine/lighting/transport/bvh.rs) excludes
sheets designated as fully transmissive, including water surfaces. They
never intercept a lighting ray or contribute a bounce. Surface indices
still refer to the original triangles for hit ordering, coverage and
emission. Cutouts and partially transmitting panes remain in the tree.

Each [trace group](../src/engine/lighting/probe_update.wgsl) follows 64
directions through static triangles, transformed instances and posed
meshes. It tests material coverage, shades hits against the live
lights and checks the path to earlier radiance before taking a later bounce.
A sky contribution requires an unobstructed ray. Moving geometry can reuse
the first static hit for the same world cell, grid, angular phase and ray
extent. The 6,784 pages hold one full-precision intersection per ray.
Where a refit can change the first surface, the page retains its static
hit. Elsewhere it can store the ordered result. An opaque static surface
that wins both tests can represent both with the same record. The group
checks up to sixteen distinct pages for a matching hash hint before
replacing the oldest available page. It must claim
the page and compare the full key before using the result. If the claim
fails, the group traces the ray. When that exact surface is still first,
its cache entry also holds the static distance and transmission on the
segment to the next probe. A different first surface needs a fresh
segment. The cache can also keep the ordered scene hit and transmission
to the neighbouring site. For consecutive refits, the renderer accumulates
both vacated and occupied bounds of rigid leaves and posed roots. The
[ray checks](../src/engine/lighting/probe_radiance.wgsl) cover the primary
segment up to its resolved hit, the full reach on a miss and the bounce
segment independently. A probe that missed several updates must still
clear the entire sweep. Changes in membership, mesh or tint, gaps in
revisions and unbounded motion invalidate the ordered hits.
A transmission query with binary mobile coverage can stop at an opaque
static blocker. After the last static layer it can also stop at the first
mobile blocker it finds. Partial layers keep their distance order.

Each resolved hit can retain an ordered sum of installed lamps up to
the first contribution that depends on a redrawn shadow face or a live
geometry test. The next update resumes at that lamp, then adds the
remaining sources before applying albedo and the radiance limit.
A linked emitter still checks its own controller. Changes to installed
source records or to the set of volatile shadow faces invalidate the
sum. Folding additional light indices into the 64 face masks can only
exclude more hits from reuse.
The light grid includes prop-mounted lamps in the installed prefix and
refreshes membership when their bounds change.

Eight phases accumulate directional radiance. A new probe seeds first-hit
planes on an 8 × 8 grid. Four phases refine the map to 16 × 16. Folded
borders preserve the octahedral seams.

[Receivers](../src/engine/lighting/probe_sampling.wgsl) test the planes
separately so a floor and wall cannot average into a diagonal opening.
Near a silhouette a finite face can end before its plane does. The sampler
checks uncertain paths against the live triangles and can look farther
through a narrow gap if the immediate neighbours are blocked. It shortens
the segment along its own direction to keep the endpoint on the correct
side of an adjoining wall. The field keeps padded bounds around all active
sites on both grids. The sampler skips empty footprints and drops corners
outside those bounds before checking the remaining cells in their original
order.

The [receiver passes](../src/engine/render/wgpu/lighting/receivers.rs)
record the actual surface position and normals before shading. The
[opaque colour pass](../src/engine/render/wgpu/renderer/passes.rs) loads the
depth from that prepass in the game and reflection captures. The passes
use invariant projected positions and matching cutout gradients.
In reflections the receiver pass clips geometry to the plane. Both planar
receiver dispatches use the padded raster scissor rounded out to whole
tiles aligned to the shared-pixel layout. This keeps shared pixels with their anchors
and preserves the full target's coordinates at partial edges. The
matching opaque shader accepts only that depth and leaves it unchanged.
Cutouts and forward layers still test the plane directly. Other colour
passes use a less-than-or-equal depth test.
The colour pass clears depth if the prepass is absent or the editor
scissors the workspace. Translucent passes only read opaque depth.
On Apple silicon with Metal tuning, the main transparent receiver pass
also prepares water-only draws during motion. Other configurations use
the forward water path for those draws until shadow history is available.
Below Maximum, water can use the diffuse answer at the underlying surface
normal. Its direct lighting, specular highlights and reflection use the
current wave and ripple normals. Maximum reuses only the fine-grid
visibility mask and evaluates diffuse light with the wave normal too.
With complete local shadow maps, the main view can give one horizontal
water sheet the last write in the unblended receiver pass. Draws on
that plane with the same water material can read the diffuse answer
directly. Other layers verify the receiver position and normal before
reuse and evaluate their own paths on a mismatch. Colour and emission
retain the original back-to-front draw order.

A compute pass tests the visibility planes and fine-grid support only
for the surviving receivers. It handles plain triangle intersections
directly and queues paths needing texture coverage or posed traversal
for [refinement](../src/engine/render/wgpu/lighting/receiver_refine.wgsl).
The plane test sums the weights of definitely visible corners. If those
weights cannot guarantee enough support, refinement reads radiance using
the resolved visibility mask and blends in wider support as needed.
Incomplete paths and weakly supported pixels use the same queue. The main
view fills newly requested triangle lists between the passes, so many pixels can
share a single search. Admission and allocation use the same negotiated
buffer, binding and dispatch limits for the eye and captures. The main
target can keep the 1 MiB request list and its 512 KiB cell range even
when two extra words per pixel for exact visibility would exceed the
binding limit. The GPU dispatches groups for the actual request count. Overflow
or a missing list selects a full scan. A separate occupancy bit per slot
keeps the regular refresh focused on active keys and deferred claims.
It expires untouched keys after twelve frames. Compatible compute
dispatches share a pass between indirect argument copies unless timing
requires separate boundaries.

Below Maximum, a 2 × 2 block can share one current-frame diffuse answer.
The [visibility pass](../src/engine/render/wgpu/lighting/receiver_visibility.wgsl)
requires identical receiver flags and geometric normals, closely matching
shading normals, at most 3 cm separation and 0.2 mm of displacement off
the same plane. One workgroup processes block leaders while three
neighbouring groups check the remaining pixels in the tile. The colour
pass reads the result after any refinement.
Depth discontinuities and creases get independent searches. Diagnostic
views and Maximum evaluate each receiver separately.

When characters or small props need a second pass, a 4 × 2 block of
pixels can request all eight coarse neighbours in advance.
Each independent receiver checks its own paths. Reflections have their own
receiver targets. Planar and cube captures can reuse their targets for
translucent receivers once opaque shading has finished. When a target exceeds
device limits, the fragment shader evaluates diffuse lighting directly.

On the portable path, structural pixels that still need a wider search
reuse the main view's request list after the refresh. The
[support pass](../src/engine/render/wgpu/lighting/receiver_support.wgsl)
assigns eight threads to each pixel, four pixels per workgroup. It tests
eight neighbours together and adds their contributions in the same order
as the serial sampler before choosing the next set. Every thread reaches
the barriers, including those for already resolved pixels. Planar and
cube captures append a support list to their primary queue, with at most
one entry per pixel up to the same 131,072-entry limit. Both kinds of
capture can borrow the main triangle index after the current motion
refresh. Their own requests use the full tree until the next refresh.
Only the main opaque view keeps fine-grid path history.
Translucent layers, diagnostics that need per-probe counters,
overflow and targets without room for the list use the serial search.

On Apple silicon with Metal, the first visibility pass uses 8 × 8
workgroups. A separate version of this kernel omits pixel history
accesses while the camera moves. Refinement runs the same wider search
serially within each thread. Other devices use 16 × 16 workgroups
and check for motion at runtime. The pipeline constant and dispatch
dimensions come from the same choice. With full-size answers bound, the
[opaque program](../src/engine/render/wgpu/world/pipelines.rs) for gameplay geometry
and two-sided models can omit the forward diffuse search on Apple GPUs
in both the main scene and reflection captures.
Targets without these answers keep the general shader. Direct shadow
tests and the precision of geometry and lighting are the same on both
paths.

For main targets above 1,048,576 pixels, Metal on Apple silicon uses
a 64 MiB triangle index when the device permits that storage binding.
This gives recent and newly visible surfaces more room to coexist during
motion. Smaller targets, devices with lower limits and other backends
keep the 32 MiB index. The [post targets](../src/engine/render/wgpu/postprocess.rs)
use the same allocation plan for admission and creation.

Set `PLACES_METAL_LIGHTING_TUNING=0` before launching to use the portable
workgroup size, support pass, opaque program and index budget on Apple
silicon. Leaving it unset or setting it to `1` enables the Metal choices.
Other values select the portable settings. Both configurations use the
same visibility tests, probe samples and shadow settings.

**Entity lighting.** By default, characters and movable props read the
same live field after probe publication. The [entity pass](../src/engine/render/wgpu/lighting/entities.rs)
uses the current draw bounds to place three samples along the vertical
centreline, near the feet, torso and head of an upright character. The
[gather shader](../src/engine/lighting/entity_probes.wgsl) blends the eight
neighbouring cells by distance along each axis. It checks cell tags,
fades weights at stored blocker planes and blends toward the outer grid
as fine coverage falls.

At each sample, the same pass looks up nearby sources in the world light
grid and checks the short list of unclustered attachments. It uses the
world's [emitter falloff and depth projection](../src/engine/render/wgpu/lighting/emitter.wgsl)
and a filtered comparison against existing atlas depth. An unavailable
grid or missing shadow face contributes no direct estimate. Global lights
and the local flashlight still reach these draws through the probe field.
The strongest visible colour channel sets the local intensity. Cubic
weights blend the directions of competing lamps separately for red, green
and blue, so crossing between them preserves the colour on each side.

The [receiver record](../src/engine/lighting/entity_light.wgsl) keeps these
local contributions across probe publications and camera movement. The
renderer refreshes a receiver when its samples move or a nearby light
changes power, colour, reach or shadow depth. It checks both the old and
new bounds of a moving light. Invalid bounds or an overflowing change
list trigger a refresh for all receivers. The world vertex shader reads
only the sample heights and combined coefficients. For shadow projection,
the three samples also share a weighted direction, inverse source distance,
angular emitter size and colour. The gather gives the middle sample half the weight and each
end a quarter. Opposing directions reduce the length of the combined
vector and fade the projection as the dominant light changes.

The directional probe terms supply the horizontal and vertical gradients.
A weakly directional sample favours upward normals. As local light takes
over, the gather reduces this bias and the diffuse exposure gain. Both
terms fade with probe support and an unlit sample stays black. Each view
blends the coefficients by vertex height. The [material shader](../src/engine/render/wgpu/world_fragment.wgsl)
evaluates them against the visible surface normal. On the shaded side it
scales each channel by the length of its coefficient vector so a strong
backlight preserves the gradient across a curved surface. Facing surfaces
use the same directions for a roughness-dependent highlight. Opaque and cutout draws
send only their ambient share to the existing screen occlusion filter.
Opacity, emission, fog and the reviewed character cavity tint still apply.

Probe publication, a grid scroll, a change in interpolation support or
a change in lighting mode refreshes the directional samples even when
every actor stays still.

These draws retain depth and normal coverage. They skip the per-pixel
light loop, shadow queries, traced visibility, reflection sampling and
the posed lighting tree. Motion alone leaves world probes, shadow depth and
reflection captures intact. An independently scheduled capture sees
the current pose. Moving or switching a light on that same actor still
updates its old and new reach. Gameplay sight uses the physical blockers
independently. Doors, electrical panels and lifts remain world casters.
Flashlight-only actors keep their special beam coverage. Enabling real
character self shadows restores the full posed path for characters.

**Projected entity shadows.** At model upload the renderer fits a
[proxy](../src/engine/render/wgpu/lighting/entities/proxy.rs) to the vertices
owned most strongly by each joint. Small nearby tips contribute to the
outline of a larger parent part, so fingers shape the hand. The renderer
keeps up to 24 parts, each with a capsule along its long axis and a convex
mesh of ten support vertices. The capsule follows the draw palette. The mesh samples
the original vertex weights, including joint blends. A short link between
adjacent joints closes gaps at shoulders and elbows. Each end follows its
own joint, and the link shares the limb's coverage. Posed shapes are
reusable until the actor, pose revision, transform, bounds, opacity or
surrounding blockers change. Feet and paws use the walkable floor under
each sole. Lift widens and fades these floor-only contacts.

The [receiver neighbourhood](../src/engine/render/wgpu/lighting/entities/receivers.rs)
uses the collision grid to find nearby walls, pillars and solid scenery.
Moving world casters such as door leaves supply current bounds. Up to four
planes clip the projection on the actor's side of each solid. A fifth
blocker shortens the radius. Only a bounded face can receive a wall
shadow. Reconstructed depth and normals must agree with that face or the
selected floor. The convex approximation can lose coverage at corners,
open doors, stair edges and slopes.

One instanced [shadow draw](../src/engine/lighting/entity_shadows.wgsl)
in the [screen pass](../src/engine/render/wgpu/screen.rs) projects each
part along the cached light direction. The receiving plane limits the
rasterized area, so an off-camera actor can cast a visible shadow.
Penumbra width grows with projection distance and emitter size. Screen
size, eye distance and light strength control the transition from a
directional footprint to capsules and then to the projected mesh outline.
On walls the projection follows the full posed axis of each part but
limits shear across its thickness. This keeps spaces between limbs and
the torso readable in grazing light. The shader blends the signed distances
to the capsule and mesh outlines before computing coverage. Small or distant
subjects and unrigged characters retain a footprint that contracts in
diffuse light. [Movable props](#movable-prop-lighting) use a rigid approximation.

The sign of the opaque HDR alpha excludes lightweight actors and emitting
pixels from projection. Its magnitude still carries the ambient share.
The batch estimates blocked radiance by channel and keeps the maximum
across overlapping parts and actors. The [resolve](../src/engine/lighting/screen.wgsl)
subtracts this once from the ordinary shaded result, preserving screen
reflections and the existing ambient occlusion calculation. Projection
needs neither a new depth map nor a separate render pass.

Small static props and characters using the full posed path use a local
footprint on each grid. A static prop batch must fit within a metre
across its bounds. Room surfaces and larger models such as door leaves
retain the extended search in the main view. Below Maximum, water and
reflected views also use the local footprint.

The main view caches
[candidate triangles](../src/engine/lighting/probe_paths.wgsl) for
small regions on a surface. A cache entry describes every segment
from one probe to that region. A fully covered region can reject the
entire bundle. Otherwise each independent receiver tests its own segment. Overflow,
a missing entry or a hit too close to an edge triggers a full tree query.
Rigid motion refreshes the instance entries along affected paths, keeping
the static prefix of each list. The [rigid tree](../src/engine/lighting/transport/tracing/bodies.rs)
publishes changed leaves and ancestors together in contiguous runs.
Cached paths refer to leaves by slot. Replacing one of several instances
of a mesh can shift a stationary instance into a different slot. A refit
therefore checks each slot's previous and current bounds and transform,
while shadow maps follow the physical casters by identity.
Tint changes update radiance while preserving geometric visibility.
Current pose bounds determine which paths
also need a posed mesh test. For close views of small models and characters,
the lookup starts with a narrower region. The refresh pass can append
candidate posed triangles in unused slots. It rebuilds that suffix from
the live pose every frame and uses the posed tree for incomplete lists.

Where storage permits, the main view also retains exact fine-grid
visibility at a pixel. Both passes can populate this history, including
when a full tree query resolves a cache miss. Reuse requires the same
world position and probe footprint. The refresh pass divides each cell
into eight octants. For each octant it marks which of the eight paths to
the corners can intersect a moving bound. This test includes the receiver
bias and both old and new rigid bounds. A possible intersection prevents
both reading and recording that path. The same rule for current pose
bounds keeps a departing actor from leaving a cached blocker. Unknown
motion invalidates all paths. A visibility hit alone still requires
checking current plane decisions, probe tags and radiance.
Changing the view or projection suspends pixel history traffic. The first
submitted steady view replaces its endpoint records before a later
view can reuse them. World-space triangle lists remain available
during movement.

With 512 KiB of spare storage, Metal and Vulkan can keep four eight-bit
masks per cell identifying valid probe sites for the current frame. Moving
views and water can skip absent sites. Each lookup still uses the actual
receiver, interpolation weights and current radiance. Without a current
mask, the sampler reads each tag directly.

On Apple silicon, the renderer can use spare memory to retain the
[opaque indirect result](../src/engine/render/wgpu/lighting/receiver_visibility.wgsl)
from the preceding frame. The position, cardinal surface normal, material
normal and sampling tier must match. The field must keep the same grid
origins, support fades and geometry generation. The
[refresh pass](../src/engine/render/wgpu/lighting/receiver_refresh.wgsl)
marks central and extended neighbourhoods touched by scheduled writes or
swept poses in the same table as the current validity masks.
A guided lookup also records the fine cell it actually reached.
Any possible change sends the pixel through the ordinary sampler. Missing
storage, unsupported footprints and diagnostic views retain live sampling.
The renderer reserves these ranges only after the required targets fit.
The eye uses 16 bytes per opaque pixel in addition to the existing
endpoint keys. At Maximum the transparent pass can use another 24 bytes per
pixel to retain just the geometric visibility mask for water. The
material shader still applies current lighting, normals and optics.
An opaque planar capture can keep its own 32-byte records at the end
of the buffer. The views share the change masks for probe sites, never
the sampled energy. The cube and reflected transparent passes retain
live sampling. Bindings follow the lifetime of the targets, world and
lighting field. The renderer accounts for retired storage until the
queue finishes the draws that used it.

With real character self shadows enabled,
[posed visibility](../src/engine/render/wgpu/posed_visibility.rs) follows
each actor's lifetime even if the runtime list moves. Instances of the
same live asset share face order and vertex indices. Each retains its
own material coverage, transformed vertices and refitted bounds.
When membership, mesh and paint are unchanged, the renderer writes
contiguous runs of changed actors to the same offsets. A held joint pose
can reuse its revision only while the clip sample, local joints and
animation state still agree. Caster invalidation includes both the
previous and current bounds of each changed actor. Translation alone keeps
settled self-occlusion. Pending self-occlusion uses the latest placement.

The [self-occlusion pass](../src/engine/render/wgpu/posed_ambient.rs)
keeps the same vertex addresses across views. Each actor traces only its
own tree, so a new pose leaves other actors' results valid. The renderer
tracks pending ranges through changes to pose, opacity, materials and
layout. The eye submits the ranges it can draw. A reflection or explicit
capture consumes all pending ranges, including actors outside the eye.
Each half of the workgroup traces one hemisphere. All 64 directions
return to their original order before the reduction, preserving the
front and back accessibility values.

[Moving sources](../src/engine/lighting/sources/moving.rs) match attachments
by stable ID. Insertion, removal and motion report the old and new powered
footprints separately, so a turn or a jump leaves the space between them
alone. Repeated changes at an identical point and radius can share one
scan of the probe grid. The lights still contribute independently.
For local and peer spotlights, the grids search the bounds of the
outer cone clipped to the range sphere. Each site then tests its distance
to that solid, including the apex and rim. Attached glows and prop bulbs
use spheres that include the emitter extent.

The near and far grids extend these footprints by 1.8 m and 5.4 m for
nearby bounce. These margins govern scheduling only. Rays still shade
their actual hits and test visibility to the source. Affected cells
replace all eight radiance phases together while retaining refined planes.
Other cells keep their history and ordinary update cadence.

Fixed fixture switches use a 4.5 m bounce margin around each aperture's
reach and refresh radiance without displacing refined planes. The scheduler
prioritizes cells by light reach, direction in the view and update age.
When more visible cells change than an ordinary burst can cover, a
switch can use up to 512 slots in the same allocation. A preliminary
pass estimates how much of the earlier bounce to keep from the loss of
incident light in each colour channel. The second pass reads the new
radiance and checks which neighbours are valid. Across these two passes,
identical rays share the complete scene hit, primary radiance and
transmission to a neighbour in a reserved prefix of the cache. A newly
valid neighbour requires a fresh test. The
[switch scratch](../src/engine/render/wgpu/lighting/probes.rs) stores
primary RGB and transmission together at full precision.

A moving caster invalidates directions by octant and dominant axis around
both positions. Changed geometry and switches use eight trace groups per
affected cell. The
[publication pass](../src/engine/render/wgpu/lighting/publish.wgsl)
combines the phases and replaces only the first-hit texels affected by
geometry changes. Unknown coverage invalidates every direction.
For ordinary refinement, publication compares each stored directional
sample and the resulting radiance at texture precision. A site can skip
tracing only after all eight phases are unchanged with stable inputs,
validity and neighbour lighting. A changed lobe, motion, light update or
field scroll wakes dependent work. Once all candidates are doing background
maintenance, the scheduler spaces out complete passes. A scheduled
background pass that coincides with a planar capture can move to the
following frame, even if another capture is due then. A new footprint,
unresolved refinement or changed site bypasses the delay.

When local motion exceeds a steady batch, the scheduler spreads work
across up to three frames where capacity permits. It keeps the oldest
requests first, then prioritizes visible and nearby support. Repeated
motion accumulates changed directions without restarting the wait.
Switches, initial coverage and changes in every direction bypass this
delay. If motion continues to exceed capacity, up to a third of the
existing budget goes to the oldest overdue changes outside switch and
initial coverage bursts. This lets vacated surfaces recover even when
other motion stays in view. Ordinary refinement takes one phase at a time.

The [resource plan](../src/engine/render/wgpu/lighting/plan.rs) sizes the
array to the installed sources and reserved slots. Available device layers
can raise the full-set ceiling up to the compact capacity of the base
budget. The renderer charges the actual depth and probe textures.

| Lighting (saved tier) | Full edge in pixels | Full sets, base / maximum | Steady full-face equivalents per frame | Steady / burst probe groups | Maintenance interval in frames | Penumbra taps beyond centre | Ambient taps |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Simple (`low`) | 256 | 12 / 36 | 18 | 18 / 96 | 6 | 4 | 3 |
| Balanced (`medium`) | 384 | 16 / 48 | 24 | 36 / 144 | 5 | 8 | 4 |
| Full (`high`) | 512 | 24 / 72 | 36 | 72 / 224 | 4 | 12 | 6 |
| Maximum (`ultra`) | 768 | 32 / 96 | 48 | 128 / 352 | 2 | 16 | 16 |

The group counts are ceilings per scheduled pass. Each group covers
64 directions. Actual traversal depends on early rejection and reuse of
unchanged hits. The maintenance interval applies only to a settled field.

[Quality changes](../src/engine/render/wgpu/renderer/scene_lighting.rs) stage buffers,
targets and shadow depth against device and memory limits. The displayed
world remains active until publication. The scene shares its geometry
between lighting presets. When both grids keep the same dimensions and
spacing, the [live switch](../src/engine/render/wgpu/lighting/mod.rs)
also shares the probe volume. Only the old field updates it during shadow
prefill. Publication transfers the latest cell ownership, ages and pending
changes with that volume. Receiver and ray intersection caches start fresh
against the replacement depth. Different grids and new worlds initialize
their own volumes. Texture replacement preserves same-world switches and
water overrides. Explicit reloads use the incoming scene.

In a `visual-diagnostics` build, select a view with
`PLACES_VISUAL_DIAGNOSTIC`. Useful [views](../src/engine/render/wgpu/diagnostics.rs)
include `direct`, `indirect`, `validity`, `world-normal` and `ssr`.
`PLACES_CAPTURE` saves a single native frame. `PLACES_CAPTURE_FRAME` selects
the ready frame.


#### Movable prop lighting

Movable props always use directional probes, including while held, asleep
or at their initial placement. Their physical geometry still participates
in gameplay visibility. Resting never inserts them into the world lighting
tree or depth atlas. Fixed scenery keeps its ordinary world lighting.
The placement's occlusion flag controls shadow casting.

The [renderer](../src/engine/render/wgpu/dynamic.rs) fits a [rigid proxy](../src/engine/render/wgpu/lighting/entities/rigid.rs)
once per shared mesh. It groups opaque triangles by projected area and
enclosed volume, then fits up to twelve parts. Boxes, cylinders and
ellipsoids describe solid pieces. Spare parts follow tight bends with
connected capsules. The draw transform places each part directly.
The [projection](../src/engine/lighting/entity_shadows.wgsl) uses the
blended source distance to estimate perspective on the receiving plane.
Its depth slope keeps contacts sharper than raised edges. The middle
probe's bounce colour preserves ambient tint under a nearly white lamp.
Small holes and intricate profiles can merge within the part budget.
Thin transparent surfaces do not fill gaps in the proxy.

### Pool reflections

The deck and glazed wall each use a lossless 2048² OpenGL tangent-space
normal aligned to ten tiles per repeat. `core:pool_tile_deck_01` uses
`pool:tex_tile_deck_normal_01` at 0.12 over 1.5 m. `pool:glazed_wall_01`
uses `pool:tex_tile_wall_normal_01` at 0.15 over 2 m. The plain wall and
wet deck keep their own finishes. Grout relief follows the base artwork,
with the same specular and shine parameters across each sheet.

[Screen rays](../src/engine/lighting/screen.rs) and [cube allocation](../src/engine/render/wgpu/reflections.rs)
follow the independent reflection setting. Off omits reflection work.
Simple uses up to 5 steps over 3 m, 32-pixel cube faces and no planar pass.
Medium uses 10 steps over 6 m and 48-pixel faces. Full uses 12 steps over
12 m and 64-pixel faces. Maximum lighting raises Full to 18 steps.
For each opaque pixel, the [screen pass](../src/engine/lighting/screen.wgsl)
estimates how much a screen hit can contribute from the strongest
reflection channel and the finish's roughness. Below 1.2% on Low, 0.9%
on Medium or 0.6% on High, only the filtered cube contributes. Screen
hits fade in up to twice that value. Maximum keeps the full search.
The first crossing reuses its measured depth gap. A wider bracket can
request one extra split. Cube filter taps grow with mip level from bases
of 2, 4 and 8 for Simple, Medium and Full.

The [refresh scheduler](../src/engine/lighting/reflections/refresh.rs)
prioritizes the anchor nearest a visible reflective surface. Both anchors
can contribute to each sample. No visible consumer means no face draw.
The renderer retains changes to hidden views and checks the bounds of
changed lights, shadows and objects against each face frustum. A missing
or dirty image can advance one face per frame. Before filtering, the
[capture filter](../src/engine/render/wgpu/reflections/filter.rs) restores
unchanged faces from that anchor's sharp mip. The shader can then filter
across seams and publish all roughness levels together.

Static cubes get a settling pass and then rest until an input changes.
Water and animated emission trigger periodic updates. After publication,
Simple, Medium and Full wait at least 180, 108 and 72 frames respectively
between scheduled sweeps of each anchor. Maximum lighting shortens Full
to 36 frames. The scheduler spaces maintenance faces apart and can defer
one frame to avoid a collision with other lighting or planar work.

The [water shader](../src/engine/render/wgpu/water.wgsl) blends directly
over the sorted scene at every tier. The [optical model](../src/engine/lighting/water_optics.wgsl)
estimates the distance through the authored volume from the viewing angle.
It retains coloured scattering and reduces transmission to a single blend
weight. Waves, local ripples, highlights and Fresnel reflections respond to
the current view. Only visible refractive glass requests a padded copy of
opaque colour and reads scene depth to guard its displaced samples.

Low lighting or Simple reflections use the filtered environment for pools.
With planar reflections enabled, Medium requests one third of each drawable
axis, High one half and Ultra three quarters. Medium reflections cap the
pool tier at Medium. Ordinary mirrors request half resolution and take
priority. The single shared target fits the largest eligible request.
The renderer refreshes a stationary pool every 8, 4 or 2 frames respectively.
During a slow walk, Medium and High reuse a capture for up to two
subsequent frames. High limits the displacement to 9.5 cm or 6% of the
lower of the two camera heights above the water, whichever is smaller.
Ultra refreshes on each moving frame. The saved view belongs to the last
successful capture. Large camera changes, crossing the waterline,
a changed plane, relevant motion and lighting changes
request a fresh capture. Reuse skips both the visibility mask and reflected
scene. The original projection addresses the stored image. Uncovered
texels fall back to the environment using coverage in the capture's alpha.

[Reflection routing](../src/engine/render/cpu/reflections.rs) matches
upward-facing ranges of either pool water finish to authored water volumes.
Only floor, wall and ceiling ranges index the level material table. Fixture
and decal sheets have independent indices and cannot claim a reflection.
When [validating the footprint](../src/engine/loader/validation/geometry.rs),
samples on an adjoining room seam use the room datum. A raised bank affects
water height only where a sample actually lies inside its footprint.
[Water surfaces](../src/engine/render/cpu/geometry/water.rs) keep separate draws
for each surface height and for dry floors, even in a single material and
spatial cell. The mesh format stays the same. Installation matches
ordered triangle corners, material, surface height and resolved opacity
against the rectangle or disc fan from each volume. Each sheet claims
its triangles once. A coincident dry floor stays separate, even at full
water opacity. A draw may share one plane across several pools. Capture
selection tests the bounds of each pool, so a gap between two offscreen
pools cannot win the capture. Ambiguous draws use a probe. Transparency
and light transmission follow the individual triangles, including the
rim of the drawn disc. Upload separates shared wet and dry vertices
so the tag cannot interpolate onto the dry floor. Swimming still uses the
disc's open interior.
The reflected camera clips geometry below the waterline and omits the
reflecting surface. For pools and mirrors the renderer limits drawing to
the projected footprint, including a margin for ripples or roughness
filtering. With culling enabled, the padded footprint also narrows the
frustum for draw selection. The camera, viewport and target size stay
unchanged. For pools the renderer clips the visible triangles to padded
horizontal bands and unions the projected ranges in each band. If this
saves coverage, the depth prepass opens only those strips. The same
depth guards reflected colour and transparency. An uncertain projection
falls back to conservative bounds.
On Apple silicon with Metal tuning, the renderer can draw the main
opaque receivers before the pool capture. The [pool visibility pass](../src/engine/render/wgpu/pool_visibility.wgsl)
tests their depth against the horizontal water plane. One invocation
checks each 8 × 8 block until the first potentially visible sample.
Each block that could contain visible water opens its projected mirror pixels,
including the maximum ripple displacement and two extra texels for
filtering and rounding. This mask intersects the existing strips. It
borrows the capture's work queue until the reflected receivers need it.
The renderer submits the eye prepass and mask together with the capture,
in that order. The main view reuses its depth and positions for that frame only.
Near the waterline, during target replacement or without suitable
receiver buffers, the projected footprint remains sufficient.
The water shader perturbs the projected reflection with the wave and
interaction normals.

Visible mirrors have priority. The capture pipelines suppress recursive
reflection sampling directly, so materials keep their main-view routing
throughout the capture. Runtime environment probes refresh a face
at a time and supply filtered radiance where a planar capture or screen-space
reflection has no information. Capture and filtering require no package records.

### Prepared world installation

The [shared geometry builder](../src/engine/render/cpu/level_build.rs)
prepares a complete world for compilation. For previews it can also compare
the [dependencies](../src/engine/render/cpu/preview_cache.rs) of the
previous mesh, prop set and individual planned batches. A fallback prop
can change the world mesh. Fixture model coverage must also agree before
the builder shares that mesh. The mesh comparison includes resolved
escalator lanes because both plates can replace floor cells. Static prop
eligibility includes magazine pickup rules. A panel with changed support
requires a fresh conduit fit. Unchanged cabinet batches remain reusable.

The [renderer facade](../src/engine/render/facade.rs) accepts a shared
loaded level from the player through `admit_shared`. The editor passes a
borrowed level through `admit_prepared`. Both use the
[GPU budget](../src/engine/render/wgpu/renderer/budget.rs) to check whether
incoming and displayed worlds can overlap. The returned `AdmittedWorld` owns the build,
assets, geometry and texture plan. Its `install` method consumes that plan.
No other device or request can reuse the admission.

For a new play session or level change, Game supplies keyed physical draws
from the prepared bodies, including barricade boards. The
[installer](../src/engine/render/wgpu/renderer/install.rs) builds them into the same
private dynamic scene as doors, elevators, panels and floating props.
The scene supplies the meshes, visibility data and texture sources for
upload. Shared meshes count once. The renderer checks the actual buffers
against device limits and charges geometry beyond the dynamic reserve to
the overlap budget. It installs the scene and its key bindings together
after the upload fence and final validation. A graphics rebuild instead
uses the displayed scene and keeps its bindings and animation playback.

The plan resolves each surface and fixture slot in order while staging
distinct missing images, including eligible prop and spawn template sheets.
The [texture worker](../src/engine/render/wgpu/texture/worker.rs) borrows
unchanged base pixels. Its batches account for fitted sizes and mip levels.
The [upload window](../src/engine/render/wgpu/renderer/upload.rs) charges
outstanding transfers until the queue reports
completion, including on cancellation. CPU conversion can proceed without
issuing a queue fence. Publication still waits for all required GPU work.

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
When the post-processing targets are ready, the renderer submits scene
shading before it asks the surface for the next image. Only the final
presentation needs that image. Direct rendering acquires it up front.
For Immediate presentation with a one-frame latency request, the renderer
presents the current image before polling for completion of the previous
image's submission. This keeps the GPU busy while bounding CPU run-ahead
even when the surface offers another drawable early. The wait is part of
the reported swap time. Other modes use a nonblocking poll.

Native GPU pass timing records on demand for the performance overlay, explicit
native traces, benchmarks and the game's [Auto settling period](GAME.md#auto-quality).
Closing the last consumer stops issuing queries and resolving new samples.
Already submitted work can retire asynchronously.
The [timer](../src/engine/render/wgpu/gpu_timing.rs) has space for 64 pass
pairs per frame. It can bracket consecutive compute batches with one pair.
Reported GPU time measures the union of included spans.
With post-processing, the scene pass renders offscreen. The normal
[resolve](../src/engine/render/wgpu/postprocess.rs) and HUD share one
pass on the presented image. Presentation or a freeze completes a pending
resolve even without HUD draws. Captures and transitions can still use
the stored image. The final copy preserves the surface colour conversion.
The renderer creates a surface view only when a pass draws to it.

### Graphics budgets and residency

The [preset table](../src/engine/quality.rs) supplies independent scale, texture,
sampler, lighting and reflection choices. `GraphicsSpec` compares the effective
request with the installed world, staged upload and last refusal. Only a
texture change needs a world upload. `Renderer::apply_frame_graphics` handles
the other changes. Lighting can wait for shadow prefill. The player commits
filtering with the rest of a selection, while a map lock or editor preview can
switch the live sampler immediately.

[Scene sizing](../src/engine/render/cpu/framebuffer.rs) rounds each physical
drawable dimension at 75%, 85% or 100%. The HUD and presentation stay native.
The CRT grid retains its 480-pixel reference width. A scale change releases
receiver history and retires size-dependent targets behind a queue fence.
The post chain charges the larger of the resident and replacement generations
when they can reuse the same allocation window.

[Texture uploads](../src/engine/render/wgpu/texture.rs) fit loose and embedded
images to the smaller of the selected longest edge and the device limit.
Source dimensions are never enlarged. The 512-pixel low-memory option is
independent of the 1024- and 2048-pixel presets. Colour and linear data retain
separate cache keys, mip filtering and class-specific wrap modes. Requested
4×, 8× and 16× anisotropy falls back to trilinear sampling at 1× on adapters
without anisotropic filtering.

The [resource limits](../src/engine/runtime/resources.rs) cover the displayed
world, incoming data, staging, auxiliary textures, attachments and retiring
resources. Draw and spawn-template sheets already belong to the world.
Only idle cache allocations add to that charge. Replacement credits each
shared catalog allocation once after trimming the incoming cache. The
incoming world assumes its full cost at publication. Pack sheets stay
local to one world.

On unload or replacement, retained pipelines switch to fallback or
incoming lighting bindings before the retirement fence. The old world's
exclusive charge remains until the queue signals completion. A prepared
request that fits after retirement waits in the upload queue and checks
the live budget again before transfer. A mirror request releases receiver
history only when doing so makes the target fit.

The renderer uses half
the selected Metal device's recommended working set by default. This
is a pressure threshold on shared memory. No
free VRAM estimate comes from process usage or system RAM. Without a device
recommendation the default is 2 GiB. `PLACES_MAP_GPU_MIB` sets a positive
whole-MiB limit, subject to a ceiling of three quarters of a known working
set and the negotiated device limits. `PLACES_LOAD_MEMORY_MIB` separately
controls the CPU loading budget (4096 MiB by default). An invalid explicit
limit fails closed. A refused graphics change retains the current world.
An explicit selection can retry a held request.

Texture preparation uses the shared CPU pool within each memory-bounded batch.
After prefetch, [fixture resolution](../src/engine/materials/fixture_sheets.rs)
checks current content once per successful catalog path or pack entry.
Placements share pixels and a content key within that preparation. Each keeps
its own fixture kind and material slot. A subsequent load or full editor
preview checks the sources again.

Compatible opaque movable props can instance with one-sided or two-sided
state. Each view builds its own visible runs. Shared environment changes
invalidate the relevant records. Movement updates the aligned placement
range and the CPU mirror used for instancing. The lower binding limit
keeps individual draws.

The main eye's [transparent order](../src/engine/render/wgpu/world/transparency.rs) lives
in frame scratch. The Blend receiver, colour and bloom emission passes
borrow the same ranges and posed spans, including non-emitting coverage.
After giving a water sheet priority in the receiver pass, the renderer
restores the original distance and tie ordering before any blending.
Glass refraction changes the colour pass bindings. Captures, shadows and direct
rendering prepare their own ranges. Transparent draws share bindings only
across consecutive compatible entries in sorted order.
GPU skinning indexes active pose candidates by mesh and palette checksum
each frame. Sharing still requires an exact palette and albedo match. A
character that loses its match refreshes its own output before drawing.

Visual style and texture filtering are presentation inputs to the renderer.
The authored side is [`PresentationLocks`](../src/engine/level/schema/presentation.rs); the
player-facing setting is owned by the game. The engine does not choose between
them; that resolution belongs to the game's settings layer.

### Prop Hunt forms

[Eligibility](../src/engine/rules/prop_hunt/eligibility.rs) checks each
placed object and the installed catalog entry. Architectural groups are
excluded by default. For mixed categories, `placement:loose` and
`placement:fitted` classify portable objects and fixed fittings in the
[asset catalog](../assets/catalog.json). This decision must be identical on
every installation with matching package dependencies. Developer pickup
permissions and optional physics overrides cannot grant disguise access.

The [form registry](../src/engine/rules/prop_hunt.rs) uses the renderer's
visible mesh, measures the transformed vertices and anchors the lowest
point to the supporting floor. A disguised player keeps the placement's
rotation and scale while aiming freely. Its upright collision hull encloses
the rotated body. Support, standing room, sight lines and route validation
use the same measurements. The [game](GAME.md#prop-hunt) owns the round.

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
The draw pose uses the elapsed portion of the NPC's existing cooldown
to release the trigger finger after a shot.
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

The [entity validator](../src/engine/loader/validation/entities.rs) groups
the checks for [actions, bindings, components, sequences and volumes](../src/engine/loader/validation/entities/).
The entry point controls their order and shares the same level context.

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
  shared-validation reason. The existing game representation check is one
  narrow example. The [explicit trim planner](../src/engine/level/trim.rs)
  belongs to level geometry. Validation and preparation share its contact,
  miter, texture phase and opening rules.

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
