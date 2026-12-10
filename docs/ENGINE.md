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

Desktop packs can store selected PNGs or GLBs as byte-exact references to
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

The **collision** and **navigation** modules turn authored shapes and compiled
records into movement queries. The game owns the player controller and feeds it
engine collision and floor information. AI and scripted actors use the same
scene rules.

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
