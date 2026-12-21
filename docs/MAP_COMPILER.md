# Map Compiler

The Map Compiler is the offline half of authoring. It reads editable project
JSON, checks it, prepares the geometry and lighting, and writes the `.placesmap`
package the game loads. It also exports complete projects, recovers their
sources, validates packages and compares a package with its source. The player
never runs this work.

For a visual build use [Build Map in the editor](EDITOR.md#saving-and-building).
For terminal use, open the folder containing the extracted app and run
`./Places.app/Contents/MacOS/places-map-compiler --help` on Mac. In PowerShell,
run `.\places-map-compiler.exe --help` inside the extracted `Places` folder.
Both use the installed assets and support headless GPU builds.

A concrete example: edit `maps/projects/movement-gym`, then build it:

```sh
./target/release/places-map-compiler build maps/projects/movement-gym \
  --level movement_gym \
  --out maps/projects/movement-gym/levels/movement_gym.placesmap \
  --asset-root "$PWD/assets" \
  --variants static,full
```

The output is a package beside the level source. Import it with the player and
launch it with `PLACES_LEVEL=movement_gym`. The editor's **Build Map** command
runs this same compiler with the same project and explicit output.

## What a build does

A build is a pipeline, not a single conversion function. The public entry point
is [`map_compiler::build`](../src/map_compiler/mod.rs) with a
[`BuildRequest`](../src/map_compiler/mod.rs).

1. **Read and validate source.** The compiler opens a standalone level JSON or a
   project member, checks the schema and semantic rules, and runs
   [`prepare_level`](../src/map_compiler/source.rs). Preparation applies
   deterministic authoring steps such as fixture alignment, ceiling-decal
   snapping and automatic baseboards. It then stitches compatible, contiguous,
   coplanar wall sections into continuous records before navigation, collision
   and lighting are prepared. Openings, gaps, material or per-face changes and
   height or thickness changes stop a stitch, and room records are untouched.
   The result becomes the package's `semantics.json`; the game does not repeat
   it.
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
3. **Prepare each requested variant.** A variant is a prepared world for one
   lighting profile. The compiler builds navigation and collision, prepares
   renderer-neutral geometry, bakes the lighting, fills lightmap atlases, routes
   reflections and prepares props. Full lighting requires native Metal on
   macOS or Vulkan RTX on Windows by default. Set `PLACES_BAKE_BACKEND=cpu`
   to select CPU deliberately. Static-only preparation does not open a bake
   device. [Backend selection and compatibility options](INSTALLATION.md#offline-gpu-lighting-bakes)
   apply equally to editor builds and compiler invocations.
   Full GPU preparation fails explicitly if a submission is rejected or a
   phase exceeds device limits. wgpu's per-buffer and per-storage-binding
   limits are separate from the application's aggregate phase memory budget.
   Full transport keeps one scene's acceleration structure, triangle attributes
   and numeric alpha on the bake device. Before building a new acceleration
   structure, the compiler packs the immutable data and checks the binding
   size and the requesting phase's storage budget. Each phase counts the
   binding once, including when it reuses the resident geometry. The budget
   also includes finished texel layers still waiting for atlas assembly on
   that device. Each atlas batch must fit its input, rectangle and job lists,
   packed pages and readback alongside those layers.
   Direct stencils use a fixed stride with a live sample count per receiver.
   The compiler checks completion even for empty rows and reports the full
   upload size including padding. The CPU can prepare one further base batch
   while the GPU integrates the current batch. Only verified visibility
   results enter refinement. Metal sizes both submissions for the maximum
   refined footprint. The direct receipt counts each dispatch, while
   receiver progress advances once the entire batch passes validation.
   The CPU mixes the two estimates and accumulates diffuse orders in order
   after validated downloads. The GPU separates indirect energy from the
   combined field. The diffuse dispatch interval includes its field readbacks.
   Metal and Vulkan bound each command by logical rows across both layers.
   Diffuse progress counts surface positions once per bounce.

   Surface filtering uploads the entire indirect field before sampling chart
   seams. Each upload window stays within one admitted tile's staging size and
   the existing light upload limit. Denoising and optional base-only recovery
   use separate ordered passes in one submission per tile. The surface receipt
   separates CPU planning and packing, encode/submit time, upload and tile
   waits, and validated readback. Wait times include queue and driver overhead.
   Chart indexing and receiver lattice bounds belong to the immutable solve
   inputs. Planning the next tile can overlap GPU filtering, but buffer reuse
   waits for completion. Atlas assembly consumes host charts one layer at a
   time after validation.
   Dispatch and readback share one submission for direct tiles and probe
   batches. Metal uses smaller batches for tracing than for activation.
   The last probe batch supplies the cumulative counters. Once
   activation readback finishes, the compiler releases the solve inputs
   before compressing the two remaining light fields. Wall density selection can
   retain the solve geometry when refinement preserves the exact caster
   inputs. Receiver and probe targets always use the final chart layout.
   Required Full builds trace paired diffuse layers together when both fields
   fit. The two layers share intersections and cache visibility, with separate
   sources, reductions and outputs. A capacity refusal before dispatch selects
   sequential GPU solves. Failed GPU work still stops the build.
4. **Capture reflection probes when needed.** Probe capture uses the installed
   [shared native renderer](ENGINE.md#runtime-systems) headlessly, independently
   of the lighting transport in step 3. Capture GPU failures are reported by
   the compiler. Device loss stops capture without retrying on CPU, even when
   CPU prefilter fallback is otherwise allowed. On Windows,
   Vulkan renders the probe views and prefilters them when the GPU bake policy
   calls for it. Full and Medium captures share a device-local HDR prefilter
   pipeline. Each capture keeps its own bindings, mip data and coverage checks.
   Ordinary reflection rendering does not itself require Vulkan ray queries.
5. **Assemble and publish.** The compiler writes record hashes, the manifest and
   the archive, then publishes atomically. A failed build leaves the previous
   package untouched.

A **bake** here means the offline light-transport solve and lightmap generation.
It is not a startup step in the game. The prepared lighting data is carried in
the package. Full GPU bakes confirm visibility in both directions before applying
authored recovery light. This check uses the same trimmed segment and leaves
physical direct and diffuse lighting unchanged.

The engine's [fixture profiles](../src/engine/lighting/tuning.rs) place wall
light sources along the authored mounting normal. Narrow emitters on deep
housings need extra clearance to keep the cage shadow near the fixture.
The housing still blocks light. The resolved offsets enter the lighting
fingerprint, so a rebuild discards lighting baked with older offsets.

## What a package contains

An ordinary package is a ZIP archive with:

- `manifest.json`, the bounded index of identity, versions, capabilities,
  dependencies, entries and quality variants;
- `semantics.json`, the validated authored level;
- content-addressed blobs for mesh, props, lighting, lightmaps, probes,
  collision and navigation;
- any embedded textures allowed by the package contract.

[`Manifest`](../src/engine/package/manifest.rs) is the runtime contract. The
current package format is `2`; see
[`src/engine/package/mod.rs`](../src/engine/package/mod.rs). The compiler writes
the same records the engine reader validates, so there is no second package
writer to drift.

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

A complete project export adds `project.json`, shared records and exact editable
sources. [`ProjectPackage`](../src/engine/package/project.rs) describes that
form. Member packages still carry ordinary `manifest.json` records, so the game
can load one member without understanding editor-only state.

## Project builds and exports

Use a project when maps link to one another or share scripts and assets.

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
prepared variant and preserves the exact source bytes for recovery.
The player follows a link by switching members within the same package.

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
identify both members and the missing marker or invalid flag before bake
or reuse. Editable source admission also checks links inside the archive.
The game checks arrival clearance and cargo at travel time.

For the [Signal Lab project](../maps/projects/signal-lab/places.project.json)
on an Apple silicon Mac, require full Metal transport and verify both members
with the same compiler and backend setting.

```sh
export PLACES_BAKE_BACKEND=metal-full-required
./target/release/places-map-compiler export-project maps/projects/signal-lab \
  --out "Signal Lab.placesmap" --asset-root "$PWD/assets" --variants static,full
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

The level editor is the visual build interface and shows live bake progress.
The bundled map compiler is a command-line tool; it does not open a separate
compiler window.

Run `places-map-compiler --help` for the authoritative list. The commands used
most often are:

| Command | Purpose |
| --- | --- |
| `build <source>` | Build one standalone map or selected project member |
| `build-project <project> --out <dir>` | Build one package per member into a directory |
| `export-project <project> --out <file>` | Build a complete multi-member package with sources |
| `import-project <package> --out <new-folder>` | Recover editable sources from a complete package |
| `check-project <project>` | Validate a project without publishing |
| `validate <package>` | Verify package structure and records |
| `inspect <package>` | Print the manifest or project index |
| `verify <source> --package <package>` | Compare one source with a package |
| `verify-project <project> --package <package>` | Compare complete project sources with a package |

Useful options:

- `--level <id>` selects a declared project member; standalone JSON takes no
  level id.
- `--asset-root <dir>` points at the installation's `assets/` directory. It can
  also come from `PLACES_ASSET_ROOT`.
- `--variants static,full` chooses the prepared lighting variants. `static` is
  the cheaper vertex-lit world; `full` includes the full lightmap path.
- `--workers N` bounds CPU parallelism. The compiler caps it at
  [`MAX_WORKERS`](../src/map_compiler/mod.rs).
- For fresh measurements, use `--force --json` on a build or export with the
  same variants, workers and backend. Verify `bypass` for the package and
  prepared lighting in a level build, and check each member's transport receipt
  for project exports. Ordinary builds can reuse verified lighting.
- `--require-current` makes verification fail when the source changed after the
  package was built.
- `--events` emits versioned NDJSON progress/results and accepts a cancel
  command on stdin. Failures carry the relevant stage and cause in the final
  event. Success reports identify the actual Full bake backend and fresh GPU
  stage receipts, per member for complete-project exports. Verified reuse is
  marked separately. These receipts are not embedded in distributed maps.
  The editor sets `PLACES_EDITOR_BAKE_ACTIVITY=1` for builds and exports.
  On the existing 100 ms progress tick the compiler can emit a
  `[places-bake-activity-v1]` JSON record on stderr. It includes the saved
  level ID and SHA-256, source, pass, variant and elapsed time. At most 64 rooms
  and 128 sample positions travel per update. An incomplete room survey is
  flagged. The editor discards mismatched and stale updates. Protocol 1 stdout
  and map packages carry no live area data.
  GPU coverage errors include measured counts and, when available, affected
  bounds and up to six examples from distinct batches or layers. Indices and
  batches start at zero. Ranges exclude the end index. A final cumulative
  mismatch does not identify the last dispatch as the faulty one. When
  observed by the editor, a failure with locations also writes one
  `[places-bake-locations-v1]` JSON record to stderr. It includes the level
  ID, SHA-256 of its saved level bytes, world positions and available surface
  or room references. The version 1 stdout event stream is unchanged.

The compiler's developer fingerprint is a rebuild identity, not a promise that
an old package is invalid. A stale package can still load if its records are
valid, but `verify --require-current` reports the difference. The runtime
refuses unsupported package formats, capabilities and hashes regardless of a
matching fingerprint.

### Prepared record validation

`validate`, currentness checks and prepared reuse use the
[Engine CPU reader](ENGINE.md#prepared-package-records) for each relevant
variant. It checks the same primary and switchable records as Play without
installing a world or opening a graphics device. A claim of no charts fails
if either mesh or prop vertices reference an atlas. The compiler also
verifies declared records outside the selected variant.

`inspect` reports the manifest or project index. A structurally sound
package can record a failed bake and pass `validate`. The failed variant
cannot count as current, be reused or enter Play. Missing or changed
installed dependencies produce validation warnings and block Play.
The writer declares payload capabilities such as shared prop streams and
switchable geometry in addition to the level's semantic requirements.

### Project verification

`verify-project` and `export-project` compare the same bounded capture with
the archive's complete editable path set and exact bytes. This includes
`places.project.json`, levels, scripts, game-mode copies and thumbnails.
Each shared source record is hash-checked before comparison with its paths.
A thumbnail replacement can require a new export while every compiled member
remains current. Thumbnails do not enter the lighting fingerprint.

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

## Lightmap capacity

Full builds add 1024 × 1024 pages as charts fill them. Each page uses
16 MiB for two RGBA16F planes in the base group and another 16 MiB for
each independent switchable group. The planner divides the 960 MiB plane
budget by that cost, up to the renderer's 40-page limit.

| Switchable groups | Total groups | Maximum Full pages |
| --- | --- | --- |
| 0 | 1 | 40 |
| 1 | 2 | 30 |
| 2 | 3 | 20 |
| 3 | 4 | 15 |
| 4 | 5 | 12 |

The page count is a ceiling. A small room pays for its actual pages.
Compact storage and exact KTX2 use the same expanded limit. The encoded
atlas has 64 KiB of additional container allowance, and the complete
ordinary map must still fit the 1 GiB archive limit. Oversized layouts
fail before the transport solve. A successful bake still needs to fit
the player device's texture and memory limits.

## Limits and deliberate boundaries

- The compiler is a native desktop tool; it is not part of the game executable.
- It does not edit source files or invent geometry. The editor owns authoring.
- It does not load a map for gameplay. `validate` and `verify` inspect records
  without starting the game.
- Reflection probe capture needs the installed renderer and a supported native
  backend; CPU-only lightmap baking does not remove that requirement.
- Full-map builds are developer operations, not Rust test fixtures. Ordinary
  compilation and tests must not depend on baking a shipped map.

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
