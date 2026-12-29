# Map Compiler

The Map Compiler reads editable project JSON, checks it, prepares geometry,
collision and navigation, and writes the `.placesmap`
package the game loads. It also exports complete projects, recovers their
sources, validates packages and compares a package with its source. The
standalone compiler owns publication. The player loads prepared records.

For a visual build use [Build Map in the editor](EDITOR.md#saving-and-building).
For terminal use, open the folder containing the extracted app and run
`./Places.app/Contents/MacOS/places-map-compiler --help` on Mac. In PowerShell,
run `.\places-map-compiler.exe --help` inside the extracted `Places` folder.
Both use the installed assets. Builds run without a graphics device.

This example builds the Movement Gym member with an explicit output path.

```sh
./target/release/places-map-compiler build maps/projects/movement-gym \
  --level movement_gym \
  --out maps/projects/movement-gym/levels/movement_gym.placesmap \
  --asset-root "$PWD/assets"
```

The output is a package beside the level source. Import it with the player and
launch it with `PLACES_LEVEL=movement_gym`. The editor's **Build Map** command
runs this same compiler with the same project and explicit output.

## What a build does

The public entry point is [`map_compiler::build`](../src/map_compiler/mod.rs) with a
[`BuildRequest`](../src/map_compiler/mod.rs).

1. **Read and validate source.** The compiler opens a standalone level JSON or a
   project member, checks the schema and semantic rules, and runs
   [`prepare_level`](../src/map_compiler/source.rs). Preparation applies
   deterministic authoring steps such as fixture alignment, ceiling-decal
   snapping and automatic baseboards. For gridded decals, admission checks
   the four projected corners after snapping and composing the tile rotation.
   An older member remains readable when its gridded decals all fit at
   the original angles. A single member must satisfy one consistent check.
   The [level planner](../src/engine/level/trim.rs)
   fits explicit bands to the supporting wall and clips runs at openings.
   The geometry budget accounts for crossing walls, exposed stair backing
   and local floor cuts before door and route checks build collision.
   Preparation retains authored boards,
   reserves space for attached runs and fills the remaining budget with
   catalog defaults before appending the attachments.
   Admission keeps the prepared wall sections in source order. Section
   endpoints can determine which room supplies a roof, which paint wins and
   how a floor is cut. The renderer groups compatible faces without replacing
   the records used for collision, navigation or attachments.
   The public source edit `stitch_wall_sections` remains opt-in. It requires
   consecutive, isolated sections with the same explicit frame, exact
   shared end, finish and flat supporting room. Openings, trim and dependent
   supports can prevent it. The game consumes the prepared `semantics.json`
   without repeating these edits.
2. **Resolve assets and dependencies.** Logical material, model and texture ids
   are resolved through the asset catalog. Every external dependency is
   recorded with a SHA-256 identity and byte size. Desktop-packed image and
   model ranges are checked as the original reconstructed bytes, so packing
   alone does not make a dependency stale. Re-encoding PNG as WebP changes the dependency
   identity even when the decoded pixels match. Re-export a map that records
   an older image or model identity from its editor project, or recover the project with
   `import-project` when the archive contains its source. Do not edit recorded
   hashes. If the archive has no editable source, obtain the original project
   or keep using the matching older installation. Use `validate` to identify
   missing or changed installed dependencies and `verify --require-current` to
   check a newly prepared release package.
3. **Prepare one world.** Build navigation and collision, emit neutral
   geometry and factor reusable prop streams. The shared [mesh builder](../src/engine/render/common/geometry.rs)
   resolves wall faces before ceilings so the package stores matching
   edge splits at wall tops. Collision keeps floor changes
   on each affected storey. Routes use the supporting room even for a
   partially supported stair. Navigation samples the winning walking
   surface. Water stays in the floor family with separate ranges for
   distinct heights and dry surfaces. Preserve authored emission,
   material assignments, transparency and fixture controls. The game and
   editor resolve emitter placement, shadows, indirect light and reflections
   [at runtime](ENGINE.md#real-time-lighting).
4. **Assemble and publish.** The compiler writes record hashes, the manifest and
   the archive, then publishes atomically. A failed build leaves the previous
   package untouched.

Reuse checks source, dependencies, record versions, catalog inputs and
[geometry revision 17](../src/engine/render/common/mod.rs). The [build script](../build.rs)
also hashes preparation file paths and contents, selected features and target
settings. That identity contributes to both the package fingerprint and the
[navigation cache](../src/map_compiler/navigation_cache.rs). Moving a preparation
file can therefore require a rebuild for `--require-current` even when the
world is unchanged. Runtime admission checks compatible packages separately.
The compiler checks canonical prepared semantics and validates the required
gameplay capabilities before accepting a cache hit.

## What a package contains

An ordinary package is a ZIP archive containing the following records.

- `manifest.json` identifies the release, target, capabilities, dependencies,
  entries and one `world` referencing the mesh, props, collision and navigation.
- `semantics.json` holds the prepared level, including the authored lights.
- Content-addressed blobs hold world records and optional shared prop data.
- Compiler inputs and navigation provenance allow verified reuse.

Mesh revision 4 and props revision 3 carry neutral surface data. There are
no lighting variants, lightmap pages, irradiance fields or reflection images.

[`Manifest`](../src/engine/package/manifest.rs) is the runtime contract. The
current package format is `3`. See
[`src/engine/package/mod.rs`](../src/engine/package/mod.rs). The compiler writes
the same records the engine reader validates, so there is no second package
writer to drift.

### Installed audio

The [editor](EDITOR.md#room-and-water-audio) stores optional
`rooms[].ambience` (`quiet_air`), `rooms[].music` (`pool_spa_01`) and
`water[].sound_profile` (`quiet_pool`) in the semantic level. Omitted fields
keep automatic ambience, no score and ordinary water. The runtime binds each
water profile to its matching compiled volume alongside the motion controls.
The collision byte layout is unchanged.

Any selection requires `level-audio-v1`. Nondefault acoustic overrides
independently require `material-acoustics-v1`. The compiler and reader
share [capability selection](../src/engine/package/world.rs). For a selected
member, [installed roles](../src/engine/audio/installed.rs) determine the
exact `audio` dependencies under the asset root, including
`audio/catalog.json`, `audio/provenance.json` and the required WAVs.
Water selects the surface, transition and wading variants together.
The package records paths, sizes and SHA-256 identities. Music and profile
files stay in the installed library. A level cannot supply a file path or
bind these roles to an ordinary emitter.

Preparation checks format, sample counts, hashes, levels, loop seams and
the library memory budget. Complete-project publication rechecks all
selected recordings against the live installation. Admission rejects a
missing or extra audio dependency. Use `verify-project` with
`--require-current` after export to check the source and installed assets
together.

### Gameplay capabilities

Maps with `doors[].horde_price`, alternating Horde waves or a configured
`game_mode.zombie_horde.round_delay_seconds` require
`zombie-horde-progression-v1`. The compiler and loader resolve the
[room access order](ENGINE.md#zombie-horde-progression) from the same
door geometry and validated window landings. Every installed plank must
be within striking distance from the exterior approach, including planks
above the crouched crossing path. Project recovery checks
door identities and prices against the editable source. A Horde build also
requires the mannequin's `mannequin_window_motion.glb` supplement, which
must match the installed rig and supply the non-looping window clip.

The [R2 hand supplement](../assets/entities/mannequin/README.md#action-mapping)
is installed with the desktop assets. It adds no authored clip selector,
member dependency, package capability or per-map hand geometry. The runtime
resolves interaction sounds from the installed [audio catalogue](../assets/audio/README.md).

A complete project export adds `project.json`, shared records and exact editable
sources. [`ProjectPackage`](../src/engine/package/project.rs) describes that
form. Member packages still carry ordinary `manifest.json` records, so the game
can load one member without understanding editor-only state. The complete
project container remains format 3. Editable level and project schemas
remain at version 1.

## Project builds and exports

Use a project when maps link to one another or share scripts and assets.

Rebuild older ordinary maps from source. For a source-bearing project
with older format 2 members, use **Open Map** in the editor to recover the
project and export again. The editor checks the index, identities, record
hashes and editable sources before extraction. It discards compiled lighting.
Player import and ordinary compiler verification require the current format.
A compiled-only map cannot supply editable sources.

```sh
# Build one member beside its source.
./target/release/places-map-compiler build maps/projects/elevator-links \
  --level elevator_lobby --asset-root "$PWD/assets"

# Export one complete package containing every member and its sources.
./target/release/places-map-compiler export-project \
  maps/projects/elevator-links \
  --out /tmp/elevator-links.placesmap \
  --asset-root "$PWD/assets"
```

The project's entry level, member order and release version are declared
in `places.project.json`. Each member declares its outgoing `transitions`.
The compiler validates the project membership, records each member's
prepared world and preserves the exact source bytes for recovery.
The player follows a link by switching members within the same package.

On Unix, a complete export can reuse a verified Final Build beside a
member's source. If that optional file is absent, the compiler builds the
member without opening each ancestor directory for the missing file.
Any candidate still goes through the same link-safe snapshot, input and
record checks before reuse.

Members with logic nodes, named arrivals or exits, carryable or NPC filters,
dwell events or floor buttons require `event-logic-v1`. The compiler and
reader share the [capability check](../src/engine/entities/logic.rs).
Existing maps without these features retain their previous requirements.

For [named arrivals](GAME.md#named-arrivals), distribute the complete
project export. A single member with transitions cannot be imported on its
own. The compiler retains the marker and latch selection in the member's
semantics and embeds each level's menu thumbnail. `check-project`,
`export-project` and `verify-project` resolve named exits against the saved
destination markers and latches in one bounded project capture. Broken links
identify both members and the missing marker or invalid flag before preparation
or reuse. Editable source admission also checks links inside the archive.
The game checks arrival clearance and cargo at travel time.

For the [Signal Lab project](../maps/projects/signal-lab/places.project.json),
use the same compiler for export and verification of both members.

```sh
./target/release/places-map-compiler export-project maps/projects/signal-lab \
  --out "Signal Lab.placesmap" --asset-root "$PWD/assets"
./target/release/places-map-compiler verify-project maps/projects/signal-lab \
  --package "Signal Lab.placesmap" --asset-root "$PWD/assets" --require-current
```

Recovery and inspection:

```sh
./target/release/places-map-compiler import-project \
  /tmp/elevator-links.placesmap --out /tmp/elevator-links-sources
./target/release/places-map-compiler inspect /tmp/elevator-links.placesmap --json
./target/release/places-map-compiler validate /tmp/elevator-links.placesmap
```

## Command-line contract

The editor displays live compiler progress. The command-line tool runs without a window.

Run `places-map-compiler --help` for the authoritative list. The commands used
most often are:

| Command | Purpose |
| --- | --- |
| `build <source>` | Build one standalone map or selected project member |
| `export-project <project> --out <file>` | Build a complete multi-member package with sources |
| `import-project <package> --out <new-folder>` | Recover editable sources from a complete package |
| `check-project <project>` | Validate a project without publishing |
| `validate <package>` | Verify package structure and records |
| `inspect <package>` | Show the selected manifest and release descriptor |
| `verify <source> --package <package>` | Compare one source with a package |
| `verify-project <project> --package <package>` | Compare complete project sources with a package |

Useful options:

- `--level <id>` selects a declared project member; standalone JSON takes no
  level id.
- `--asset-root <dir>` points at the installation's `assets/` directory. It can
  also come from `PLACES_ASSET_ROOT`.
- `--compact` requests lossless compact storage for `build` and `export-project`.
  Both compare compressed prop layouts and preserve the decoded records.
- `--workers N` bounds CPU parallelism. The compiler caps it at
  [`MAX_WORKERS`](../src/map_compiler/mod.rs).
- `--force` bypasses package and navigation reuse. `--json` returns a
  machine-readable result with phase timing and cache decisions.
- `--require-current` makes verification fail when the source changed after the
  package was built.
- `--events` emits [protocol 2](../src/map_compiler/events.rs) newline-delimited
  JSON on stdout. The editor reads progress and the final outcome. Sending
  `{"command":"cancel"}` on stdin or closing it requests safe cancellation.
- Lighting profile and backend arguments have been removed. Update both the
  editor and compiler when switching package formats.

The compiler exits with 0 after completion, 1 for an operation failure and
2 for invalid arguments. A build, export, recovery or project check stopped
at a cancellation checkpoint exits with 130 and reports `cancelled` in event
mode. A cancelled publish leaves the previous package intact. Once publication
or verification succeeds, a late request cannot change that result. A reused
package reports `rebuilt: false` and includes the reuse reason.

The editor uses `open-project-package` for editable recovery and passes
`--expect-project-index` to guard updates against an external change.
[Release tooling](../release/package_zip.py) uses `--debug repack` to read
Zstandard records through the bounded Rust reader.

For curved walls the checker projects the boxes onto each inner, centre
and outer chord. The intervals must cover the full span from base to roof.
The separate coarse-curve warning compares the polygon with an ideal arc.

The [geometry checker](../src/map_compiler/geometry_check.rs) labels
colliders from the level's solid spans and compares them with the engine's
collision boxes. It reports a missing rectangular cut as `opening-unused`
and a clipped one as `opening-partial`. Both are warnings. They do not
resize the opening, a pane or its blocker during preparation.

### Prepared record validation

The [Engine CPU reader](ENGINE.md#prepared-package-records) checks mesh,
prop, collision and navigation records without opening a graphics device.
Verification also checks hashes for the remaining declared entries.
`inspect --json` adds a `descriptor` to the selected manifest. `validate` reports missing or
changed dependencies as warnings. Play rejects those dependencies.

For linked maps, validate the complete project. A detached level can match
its source while lacking the surrounding project required for play.

### Project verification

`verify-project` and `export-project` compare the same bounded capture with
the archive's complete editable path set and exact bytes. This includes
`places.project.json`, levels, scripts, game-mode copies and thumbnails.
Each shared source record is hash-checked before comparison with its paths.
A thumbnail replacement can require a new export while every compiled member
remains current. Thumbnails do not enter the prepared world fingerprint.

`verify-project --json` returns a project object. The previous array of
unchanged per-level reports is now the `members` field. Top-level `current`
requires every member and editable source to match. `source_differences`
lists a `path` and a `kind` for each discrepancy. `missing` and `extra`
describe paths in the package relative to the captured project. `stale`
means the archived bytes passed integrity checks but differ from the
capture. A `corrupt` record also supplies an `error` and clears the project's
`integrity_valid` flag. The human report lists the same paths.

Ordinary verification reports differences. With `--require-current`, the
compiler prints the report and exits with status 1 for a stale or invalid
project. Incompatible project IDs, membership or unreadable indexes still
fail admission. Single-map `verify` keeps its existing report.

## Limits and deliberate boundaries

- The editor invokes the native `places-map-compiler` executable for package
  builds and exports. The [player entry point](../src/main.rs) also dispatches
  two developer tools before starting the game. `places --check-geometry`
  runs the [geometry checker](../src/map_compiler/geometry_check.rs) and
  `places --repair-geometry` produces a repair plan. Neither builds a package.
- It does not edit source files or invent geometry. The editor owns authoring.
- It does not load a map for gameplay. `validate` and `verify` inspect records
  without starting the game.
- Full-map builds are explicit developer operations. The Cargo checks run
  without preparing a shipped map.

## Reference

- Compiler API and pipeline: [`src/map_compiler/mod.rs`](../src/map_compiler/mod.rs)
- Command-line front end: [`src/map_compiler/application.rs`](../src/map_compiler/application.rs)
- Source preparation: [`prepare_level`](../src/map_compiler/source.rs)
- Project build planning: [`src/map_compiler/project.rs`](../src/map_compiler/project.rs)
- Complete export and recovery: [`src/map_compiler/distribution.rs`](../src/map_compiler/distribution.rs)
- Verification: [`src/map_compiler/verification.rs`](../src/map_compiler/verification.rs)
- Package manifest: [`Manifest`](../src/engine/package/manifest.rs)
- Package reader: [`src/engine/package/world.rs`](../src/engine/package/world.rs)

See [ARCHITECTURE.md](ARCHITECTURE.md) for the end-to-end flow and
[EDITOR.md](EDITOR.md) for the authoring side of the same build.
