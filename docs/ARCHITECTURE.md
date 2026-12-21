# How Places fits together

Places is a first-person sandbox engine. Four parts share one Rust crate.

- the **engine**, which owns the shared scene, assets, simulation and
  [renderer](ENGINE.md#runtime-systems);
- the **game**, whose [play loop](GAME.md#the-play-loop) handles input and
  coordinates movement, interaction and presentation;
- the **editor**, which lets an author change the editable source; and
- the **Map Compiler**, which turns that source into the package the game loads.

A **package** is the compiled `.placesmap` file. It is a ZIP archive carrying
the validated level, prepared geometry, collision, navigation and baked
lighting. A **bake** is the offline calculation of light transport and the
resulting lightmaps; the game never bakes a level while it is running. The
**runtime** is the running game process. The **asset catalog** is
`assets/catalog.json`, the data file that maps stable ids such as `core:desk` to
model and [PNG or WebP texture files](ENGINE.md#what-the-engine-owns).
Level loading shares the runtime CPU workers across independent image decodes.
Graphics changes also prepare textures for players and other characters that
will stay in the world when the renderer switches quality.

## One walk through the whole system

Try this in a source checkout. In [Ragdoll Lab](../maps/projects/ragdoll-lab/README.md),
you can check one interaction all the way from the editor to the player.

```sh
./target/release/places-editor maps/projects/ragdoll-lab
```

1. **Test Map** runs a private snapshot of the current level and script buffers
   inside the editor. **Play Here** changes only the starting pose. Press
   **Esc** to return to editing. Save the mannequin interaction for the player.
2. **Build Map** saves the project and starts
   `places-map-compiler build maps/projects/ragdoll-lab --level ragdoll_lab`.
   The compiler writes `levels/ragdoll_lab.placesmap` beside the source.
3. The package contains a manifest, the prepared world and the validated
   `semantics.json` level record. The original JSON is not needed to play.
4. In the player choose **Explore → Import file** and select the package.
   Open Ragdoll Lab. The equivalent terminal commands are below.

   ```sh
   PLACES_ASSET_ROOT="$PWD/assets" \
     ./target/release/places --import \
     maps/projects/ragdoll-lab/levels/ragdoll_lab.placesmap
   PLACES_ASSET_ROOT="$PWD/assets" PLACES_LEVEL=ragdoll_lab \
     ./target/release/places
   ```

5. Walk toward the mannequin straight ahead. When the hand appears, press
   **E**. The mannequin falls onto the mat. This checks the built lighting,
   the authored interaction and the transition from animation to physics.

The [editor preview worker](../src/editor/viewport/preview.rs) accepts one
kind of work per request. An edit shows the current selection of visible objects,
a local lighting preview uses the full scene around a region, and a test runs
the unsaved map without writing a package. Only the last two report progress.
The script checker and the test use the same [snapshot routine](../src/editor/document/scripts.rs).
Once the renderer finishes reading the snapshot, the editor hands it to the
test session. The editable document and undo history stay in the editor.

For [builds and exports](EDITOR.md#saving-and-building), the
[editor footer](../src/editor/ui/bake_progress.rs) displays stage-local work
from compiler events. The [error log](../src/editor/operation_feedback/error_log.rs)
belongs to the retained failure and stays independent of later build receipts.

## Dependency direction

For Zombie Horde, the [editor](EDITOR.md#zombie-horde-progression) authors
door prices, round rules and intermission length. The [compiler](MAP_COMPILER.md#what-a-package-contains)
checks room access and declares the package capability. The
[engine](ENGINE.md#zombie-horde-progression) owns the run, player balances
and the lifetimes of robots and defeated actors. The game reports installed
boards by entry. The engine waits for the last board to come off and samples
the window clip from the traversal clock used for collision. The [game](GAME.md#lan-play) projects the same host
world and individual player state to up to three guest connections.

The crate root exposes the four modules as siblings
([`src/lib.rs`](../src/lib.rs)):

```text
engine  <-  game
        <-  editor
        <-  map_compiler
```

The engine is the shared base. It has no dependency on the editor or the
compiler's build orchestration. The game, editor and compiler all speak the
engine's authored scene and package types. The editor also calls shared Map
Compiler preparation functions for previews and Quick Test, and launches the
compiler executable for final publication. The [editor](EDITOR.md) shows the
configured Full backend before launch. The [compiler](MAP_COMPILER.md) reports
which levels actually ran transport and which reused verified lighting.
The compiler can prepare records without the game or its menus.

The editor keeps [Basic room selection](EDITOR.md#basic-authoring) in the
workspace. Its [perimeter planner](../src/editor/document/wall_edit/perimeter.rs)
subtracts shared intervals by elevation and resolves corners against the
proposed walls before one checked document edit. The engine and compiler
receive ordinary wall records.

A few shared admission checks cross the usual line today: engine validation
calls the trim check in
[`src/map_compiler/trim.rs`](../src/map_compiler/trim.rs), and shared scripting
and entity validation use the game's representation eligibility. Treat those as
shared validation helpers, not permission for the engine to own application
policy. New feature policy belongs in the subsystem that owns the feature; keep
the editor, game and compiler integrations thin.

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
project identity, release version, automatic Places target, compiler and
lighting fingerprints, capabilities, content dependencies, archive entries and
quality variants. The lighting fingerprint covers the
[wall light source offsets](MAP_COMPILER.md#what-a-build-does) and the solver
revision for [wall lighting across room boundaries](ENGINE.md#wall-lighting-across-room-boundaries).
Engine owns the [bounded CPU readers](ENGINE.md#prepared-package-records)
for prepared records. [Compiler validation and reuse](MAP_COMPILER.md#prepared-record-validation)
and [Play](GAME.md#choosing-and-loading-a-place) share these checks. Only
Play attaches runtime assets and submits a world for GPU installation.

A complete project export is described by
[`ProjectPackage`](../src/engine/package/project.rs). It adds a `project.json`
index, shared content-addressed records, a member map for each level, and exact
editable sources. The game can select one member. The compiler can recover the
sources and [check their exact paths and bytes](MAP_COMPILER.md#project-verification)
independently of each member's prepared lighting.

The current format constants are:

| Contract | Current value | Defined in |
| --- | --- | --- |
| Authored level | `places-level`, format 1 | [`LevelDef`](../src/engine/level/mod.rs) |
| Editable project | `places-project`, format 1 | [`ProjectManifest`](../src/engine/project/mod.rs) |
| Map package | `places-map`, package format 2 | [`src/engine/package/mod.rs`](../src/engine/package/mod.rs) |
| Project package | `places-project-package`, format 3 | [`src/engine/package/project.rs`](../src/engine/package/project.rs) |

## Runtime flow

The player starts in [`game::run`](../src/game/mod.rs). Startup resolves the
asset root and user paths, loads `settings.json`, creates the window and
renderer, then asks [`LevelManager`](../src/engine/loader/manager.rs) what maps
are installed. The main menu is static and starts without a loaded world.
**Build/Edit Levels** [releases the player](GAME.md#starting-up) before starting
the [native editor](EDITOR.md#what-belongs-to-the-editor) from the same
[installation](INSTALLATION.md#0150-hosted-downloads). Both use the engine's
desktop SDL startup and installed assets. Explore loads a
selected entry through the loader, which reads and validates the package into a
[`LoadedLevel`](../src/engine/loader/mod.rs). The [renderer facade](../src/engine/render/facade.rs)
checks the [map GPU budget](ENGINE.md#runtime-systems) for the incoming and
displayed worlds together, including during live graphics changes. The game
stages the admitted world across frames. Installing a new level resets the
player and entities. A graphics-only change preserves their state.

The game owns input, menus, player movement, checkpoints, local LAN sessions and
the application state machine. The engine owns scene validation, collision,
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
The [game's Graphics menu](GAME.md#the-play-loop) reads the selected present
mode from the renderer to show a VSync fallback.
The [renderer](ENGINE.md#runtime-systems) selects the window's color format
and keeps the scene and HUD on the same output path.
[Arched passage shading](ENGINE.md#arched-passage-shading) joins the inner
surface across mesh and lightmap boundaries during geometry preparation.
[Lightmap capacity](MAP_COMPILER.md#lightmap-capacity) depends on the page
area and switchable group count. The renderer checks unique layers against
the device before uploading them.
The [lighting lookup under overhangs](ENGINE.md#lighting-under-overhangs)
checks which area can supply ambient fill beneath a solid ceiling feature.
[Pool reflections](ENGINE.md#pool-reflections) share the renderer's planar
capture with mirrors and retain the packaged probes as a fallback.
The engine's [door renderer](../src/engine/render/common/doors.rs) places the moving leaf's
lighting samples relative to the fixed frame.
For [LAN play](GAME.md#lan-play), the game samples the host world and the
session worker schedules framed messages on the socket. The
[engine](ENGINE.md#runtime-systems) identifies reset bodies and routes
interaction messages to the initiator. The game owns visit lifetimes,
prop versions and linked travel deadlines. During package
transfer the [transport](../src/game/multiplayer/transport.rs) bounds idle
waits within the [package worker's](../src/game/multiplayer/package.rs)
stream deadline. The game sends wave
requests and airborne stance to the [character animator](ENGINE.md#runtime-systems)
for the player mannequins.

The Map Compiler prepares source and publishes packages outside the player. It
selects and requires the native GPU backend by default for
[Full lighting](MAP_COMPILER.md#what-a-build-does) and runs the engine's shared
transport stages. Each attempt shares immutable transport geometry on one device.
The engine checks geometry and phase capacity before building the acceleration
structures for that scene. Phase budgets include completed texel layers
until the atlas writer consumes them.
The [transport solver](ENGINE.md#runtime-systems) tracks submitted batches
through readback. It bounds direct stencils, diffuse lighting and probe
tracing on Metal and maps submissions back to the original receivers. The
[compiler](MAP_COMPILER.md#what-a-build-does) matches these positions to
saved rooms and the [editor](EDITOR.md#day-to-day-reference) draws temporary
guides for the matching document.

A failed GPU submission stops a GPU-required build. The
editor consumes the compiler's result events, including
stage receipts, without adding diagnostic logs to map packages. The
[transport solver](ENGINE.md#runtime-systems) collects evidence of missing
writes. The [compiler](MAP_COMPILER.md#what-a-build-does) binds affected
locations to the saved source digest. The [editor](EDITOR.md#day-to-day-reference)
checks that digest before framing a sample or selecting an object.

The [engine renderer](ENGINE.md#runtime-systems) retains level-owned contact
shadow floor samples and reuses visibility only for unchanged footprints,
view and transport geometry. The [editor](EDITOR.md) supplies visible workspace
bounds for authoring frames without changing the camera projection. Its
[authoring tools](EDITOR.md#day-to-day-reference) share the placement floor
with the 3D grid. The editor document derives portable IDs from new level names
and validates destinations before publishing sources and project membership.

The [item physics world](ENGINE.md#runtime-systems) owns the cached shape
bounds, [swept carry motion](../src/engine/physics/hold.rs), pose recovery
and [character joint behavior](../src/engine/physics/ragdoll.rs).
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
| `src/engine/` | Shared scene, assets, loader, packages, runtime systems and renderer |
| `src/game/` | Player application, settings, menu, LAN and frame loop |
| `src/editor/` | Native editor documents, panels, previews and tool processes |
| `src/map_compiler/` | Offline preparation, baking, publication, verify and CLI |
| `assets/` | Installed asset catalog, models, textures and audio |
| `maps/projects/` | Canonical editable projects |
| `maps/compiled/` | Loose local exports; not the source of truth |
| `maps/levels/` | Release map inventory and distribution notes |
| `maps/archive/` | Retired editable sources retained outside the release inventory |

## Read the four guides

- [Engine](ENGINE.md)
- [Game](GAME.md)
- [Editor](EDITOR.md)
- [Map Compiler](MAP_COMPILER.md)

Useful existing references:

- [Editor controls and workflow, including spawn templates](EDITOR.md#basic-authoring)
- [Installation, paths and source verification](INSTALLATION.md)
- [Map distribution](../maps/levels/README.md)
- [0.14.0 release notes](0.14.0/README.md)

When a change alters subsystem ownership, a dependency, a public API or a data
contract, update the matching guide and this index. Keep commands and links
verified against the current source rather than copying old architecture notes.
