# Map Compiler

**Places Editor 0.15.0** includes the compiler. Use [Build Map](EDITOR.md#saving-and-building)
for one level or **Project/Export → Export complete project** to share linked levels
and retain their editable sources. **Places** imports and plays the resulting
`.placesmap`. Both applications use the [installed asset library](INSTALLATION.md).
The two shipped executables are `places` and `places-editor`.

For a headless check, run `./Places.app/Contents/MacOS/places-editor compile --help`
beside the extracted Mac app. In PowerShell, run
`.\places-editor.exe compile --help` inside the extracted `Places` folder.
The [editor entry point](../src/bin/places-editor.rs) dispatches an exact first
argument of `compile` before editor startup, user state, SDL, audio or graphics.
Use an explicit path such as `./compile` to open a project with that name.

For a saved project from [Build your first map](https://github.com/csd113/Places/wiki/Build-your-first-map),
use the project directory and a new output path in an existing writable
folder. Replace the two sample paths below. Run these commands from the
checkout containing the matching build and assets.

```sh
project="/path/to/reading_room"
out="/path/to/exports/reading-room-level.placesmap"
./target/release/places-editor compile build "$project" --level reading_room \
  --out "$out" --asset-root "$PWD/assets"
./target/release/places-editor compile verify "$project" --level reading_room \
  --package "$out" --asset-root "$PWD/assets" --require-current
```

## What a build does

The native editor and [CLI](../src/map_compiler/application.rs) submit a
[`BuildRequest`](../src/map_compiler/mod.rs) and a typed operation to
[`job::execute`](../src/map_compiler/job.rs). The request identifies the
source, optional member, destination, asset root, CPU budget and storage
and reuse options. A job context owns progress and cancellation. Builds,
complete exports, project checks and recovery return a `BuildReport` on
success. The job distinguishes cancellation from failure. Verification has
separate member and project reports. The CLI handles terminal output, signals
and event serialization. The editor reads the job result directly in process.
Neither path needs a rendering device.

The [compiler root](../src/map_compiler/mod.rs) exposes the request and
report types. The private [build coordinator](../src/map_compiler/build/mod.rs)
resolves a `MemberPlan` from one source snapshot and the job's asset inputs.
[Validation](../src/map_compiler/validation.rs) admits the level before
[dependency resolution](../src/map_compiler/build/dependencies.rs).
[Identity](../src/map_compiler/build/identity.rs) and [reuse](../src/map_compiler/build/reuse.rs)
consume the same plan. A miss moves it into [world preparation](../src/map_compiler/build/world.rs),
then [record encoding](../src/map_compiler/build/entries.rs) and
[capability selection](../src/map_compiler/build/capabilities.rs) feed the
package writer. See the [compiler tree](REFACTOR_TREE.md#map-compiler).

The process selects its asset installation at startup. A build cannot change
the asset root used by another job or an open preview. Each job carries its
own worker limit, cancellation flag and progress reporter into nested
[engine work](../src/engine/runtime/work.rs), including scene preparation
and navigation. The editor reserves CPU capacity for input and display when
possible. Headless jobs use the [CLI worker budget](#options).

1. **Capture saved inputs.** A standalone level supplies its own ID, release
   and source bytes. A project build reads the manifest and captures the
   declared editable files, checks the links and retains the selected member
   for preparation. Scripted levels need their owning project. The compiler
   attaches the selected script sources and validates them. It never writes
   prepared values back into the editable document. If a coupled editor save
   is pending, let the save finish or reopen the project in Places Editor to
   [recover the transaction](../src/editor/document/save/staged/recovery.rs)
   before compiling. Keep the journal and its staged files together.
2. **Validate and prepare.** [`prepare_level`](../src/map_compiler/source.rs)
   aligns fixtures, snaps ceiling decals and generates automatic baseboards.
   Gridded decal checks account for rotation and projected corners. The
   [trim planner](../src/engine/level/trim.rs) fits supported bands, clips
   openings and reserves room for attachments alongside authored boards.
   Admission checks structural clearances, asset references, geometry budgets
   and gameplay constraints. Wall sections stay in source order because their
   ends affect roof selection, paint, floor cuts, collision and attachments.
   [Directed walls](#directed-wall-collision) retain their centreline endpoints
   and face assignments. `stitch_wall_sections` is an explicit source edit.
   A build never invokes it to simplify a level.
3. **Resolve dependencies and check reuse.** The compiler and editor preview
   share scene asset discovery for models, materials, textures and appearances.
   Publication also checks game requirements such as generated parts, rig
   supplements and installed audio. A job shares its catalog, dependency
   identities and bounded model and texture caches across preparations.
   Asset paths, byte counts and SHA-256 digests refer to the original bytes
   reconstructed from installed packs. Repacking those bytes preserves their
   identity. Re-encoding an image can change it even if the pixels match.
4. **Prepare one world on a miss.** Collision supplies the physical inputs to
   navigation. The [mesh builder](../src/engine/render/cpu/geometry.rs)
   resolves walls before ceilings to align edge splits at wall tops. Routes
   and navigation use supporting surfaces. Water retains distinct ranges by
   height and dry surfaces stay separate. The compiler emits neutral mesh
   and prop streams with material assignments, transparency, emission and
   fixture controls. The game reads the prepared `semantics.json`.
5. **Encode, verify and publish.** The compiler stages records and a manifest,
   checks the written archive and rechecks the captured inputs and destination
   before [atomic publication](#publication-and-cancellation). A verified hit
   returns the existing package without replacing it.

### Reuse and provenance

A member's `compiler_fingerprint` includes the compiler name and version,
package and level formats, record versions, geometry revision, rim backing,
source identity, referenced catalog definitions, dependency identities and
preparation code. Standalone input uses the exact level bytes. A
[project member](../src/map_compiler/project.rs) includes project ID and
release, level bytes and the attached script sources. A thumbnail change can
require a new project export while every member remains current.

[`build-inputs.json`](../src/engine/package/catalog_inputs.rs) revision 2
records these inputs for each member.

| Field | Use |
| --- | --- |
| `source_sha256` | Identifies the standalone source bytes or the project member inputs described above. |
| `catalog_inputs` | Records the catalog entries the level uses, including indirect material and image references and absent lookups. A formerly missing definition becoming available can invalidate the member. |
| `compiler_code_sha256` | Identifies the preparation code and build inputs used to make the records. |
| `compact` | Records the storage profile. An ordinary balanced build can reuse a current compact output. A compact build requires compact output. Complete export matches the requested profile exactly for each member. |
| `catalog_sha256`, `tool_sha256` | Identify the original full catalog and executable. An unrelated catalog addition or a change confined to the editor UI does not by itself invalidate prepared content. |

[`build.rs`](../build.rs) hashes sorted relative paths and contents under
`src/engine` and `src/map_compiler`, excluding tests and the compiler's
`application.rs`, `job.rs`, `events.rs` and `progress.rs` at the compiler
root. The hash also includes build and toolchain files, selected built-in
assets, the target, target features and
selected Cargo features. Moving a preparation file or changing target can
therefore affect `--require-current`. Runtime admission separately checks the
supported format, release, capabilities, records and installed content.

Reuse compares the prepared semantics, release and dependencies and verifies
record integrity. A matching fingerprint alone cannot establish a hit.
For a [complete export](../src/map_compiler/project_cache.rs), each candidate
must also match the member ID, owning package ID, release, target Places
version and compiler name. A sibling build goes through the same checks as
an existing archive member.

[Navigation](../src/map_compiler/navigation_cache.rs) can be reused
independently from an existing output or, for a member build, the project's
`<project-id>.placesmap`. Its key includes physical and script inputs,
grid spacing, preparation code and the digests of the ordinary collision
record and any directed wall record. Moving a segment endpoint changes the
navigation inputs even if its room stays the same. The compiler checks
`navigation-inputs.json`, the decoded grid, report counts and archive
integrity. If the optional provenance exceeds its size limit, the compiler
omits it and a later navigation preparation recomputes the grid.

## What a package contains

Ordinary and complete project archives both use format **3**. The editable
level and project schemas are version **1**. Use the current compiler and
source project when a package needs rebuilding.

- [`manifest.json`](../src/engine/package/manifest.rs) identifies the member,
  package ID, release, target Places version, required capabilities,
  dependencies, record hashes and one `world`.
- `semantics.json` holds the canonical prepared level, including authored
  lighting, gameplay rules and attached script sources.
- Content-addressed blobs hold mesh revision 4, props revision 3, collision
  revision 1, directed wall collision revision 1 when needed and navigation
  revision 2. [Prop storage](../src/map_compiler/storage.rs)
  may replace repeated data with a recipe and shared streams when the layout
  fits runtime limits and reduces both raw and estimated archive bytes.
  Reconstruction preserves the exact prepared stream.
- Compiler input and navigation records support verification and reuse.

A [complete project](../src/engine/package/project.rs) adds `project.json`.
It maps each member's logical entries and each declared editable path to
shared physical records. The player can select one member's manifest and world
without extracting a project. An ordinary build contains no editable project.

The [release descriptor](../src/engine/package/release.rs) distinguishes a
map's stable `package_id` from its authored `package_version` and the
`places_version` stamped by the compiler. A complete export uses the project
ID and release across all members. Playback and source recovery require the
exact Places target version. For an update to a player's installed copy,
keep the package identity and raise the numeric release when the content
changes. A lower release or different content under the same release is
refused.

The [archive writer](../src/engine/package/archive.rs) uses ZIP Deflate for
bootstrap metadata, including member manifests and semantics addressed by hash
inside a project. Heavy records can use Zstandard (ZIP method 93). Read them
through the bounded engine reader. [Format limits](../src/engine/package/mod.rs)
include 1 GiB decoded per member, 2 GiB for a project and 8,192 archive
entries. The project index allows up to 1,024 editable files totaling 64 MiB,
including up to 256 scripts. Individual roles have tighter limits.

### Directed wall collision

The editable level keeps axis-aligned `walls[]` and directed
[`wall_segments[]`](../src/engine/level/wall_segment.rs) separate. Each
segment runs from `start` to `end` in XZ, with a base `y`, thickness,
optional height and surface finishes. The [room and roof resolver](../src/engine/level/surfaces/segment.rs)
splits the run at changes in support. Each collision slice spans the real
wall thickness and reaches the highest roof point on its interval. Visible
faces follow the local roof profile.

Use `places-editor compile inspect <package> --json` to see the selected
member's `world` and `required_capabilities`. Every member has
[`world.collision`](../src/engine/package/collision.rs) (`PCL1`) for ordinary
boxes, floors, ceilings, water and ladders. A member with directed segments
also requires `oriented-walls-v1` and `world.oriented_collision`, a separate
record with role `oriented-collision`. Members without segments omit both.

The [companion record](../src/engine/package/collision/segments.rs) (`PCS1`)
stores each slice's start, unit tangent, length, half thickness and vertical
limits in segment and slice order. The two collision records together allow
at most 128 MiB and 4,194,304 solids. The reader checks counts, finite values,
order and geometry against the member's prepared semantics. Missing, extra
or inconsistent slices and trailing bytes fail validation.

The [collision index](../src/engine/collision/index.rs) uses conservative
world bounds to find candidates. The [movement solver](../src/engine/collision/movement.rs)
tests the actual rotated rectangle against the player's square body and
circular navigation agents. Sight and interaction rays use the same local
frame. [Physics](../src/engine/physics/collision.rs) installs a rotated
cuboid for each slice.

### Live lighting

The player and editor compute [lighting](ENGINE.md#real-time-lighting)
at runtime, including shadows, indirect light and reflections. Changing
lighting quality uses the same prepared world. The authored
`GlobalIlluminatorDef.bake` field controls scene inclusion for
[directional lighting](../src/engine/lighting/directional.rs) and
[celestial visuals](../src/engine/level/celestial.rs). It never schedules
offline work.

### Installed audio

The [editor](EDITOR.md#room-and-water-audio) stores optional
`rooms[].ambience` (`quiet_air`), `rooms[].music` (`pool_spa_01`) and
`water[].sound_profile` (`quiet_pool`) in the semantic level. Omitted fields
keep automatic ambience, no score and ordinary water. The runtime binds each
water profile to its matching compiled volume alongside the motion controls.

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
the library memory budget. Play can decode the checked recording bytes
during [worker preparation](ENGINE.md#room-acoustics-and-playback). The
decoded samples and acoustic scene stay local to that visit. Complete-project
publication rechecks all
selected recordings against the live installation. Admission rejects a
missing or extra audio dependency. Use `verify-project` with
`--require-current` after export to check the source and installed assets
together.

### Prop Hunt

A playable [Prop Hunt](EDITOR.md#prop-hunt) member requires both
`game-modes-v1` and `prop-hunt-v1`. Its immutable mode copy contains the
timers and allowed model IDs. The semantic level holds the two lists of
team starts. The [playable checks](../src/engine/rules/game_mode/hunt.rs)
run separately from draft validation. A playable round needs at least one
start per team and room for the advertised visitors alongside placed
characters. Disable player health, starter weapons and gameplay saves.
Remove active encounters and outgoing transitions from the round's map.

The compiler resolves actual visible placements through the same catalog,
materials and mesh admission used for drawing. Each allowed model needs at
least one suitable placement. The [route check](../src/engine/rules/prop_hunt/routes.rs)
uses final collision and navigation to find a reachable spot for each Prop
to see and copy a full-size disguise. It also runs on reused navigation
and during `validate` with matching assets. Use `verify-project`
with `--require-current` to check the saved project against a complete export.

### Gameplay capabilities

The compiler derives capabilities from the prepared level. For example,
switched fixtures require `light-circuits-v1`, celestial visual definitions
require `celestial-visuals-v1`, and cinematic sequences require
`live-cinematics-v1`. Members with attached scripts declare the supported
Luau host features even for calls that cannot be found by inspecting text.
The engine checks these declarations against the semantics on load.

The compiler declares `actor-lifecycle-v1` for scripted members, inactive
placements, routes owned by spawn points and lifecycle actions. The
optional prop field `start_active` defaults to true. The loader validates
placement eligibility, the character budget, action targets and distinct
owner lists. A route ID may resolve to a spawn point. Its template supplies
the movement body and the point supplies the starting pose for clearance
checks. See [actor lifetimes and encounter scopes](EDITOR.md#actor-lifetimes-and-encounter-scopes).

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

Members with logic nodes, named arrivals or exits, carryable or NPC filters,
dwell events or floor buttons require `event-logic-v1`. The compiler and
reader share the [capability check](../src/engine/entities/logic.rs).

For [named arrivals](GAME.md#named-arrivals), distribute the complete
project export. A single member with transitions cannot be imported on its
own. The compiler retains the marker and latch selection in the member's
semantics. Complete exports include declared menu thumbnails. The entry
level can use the project image when it has no thumbnail. `check-project`,
`export-project` and `verify-project` resolve named exits against the saved
destination markers and latches in one bounded project capture. Broken links
identify both members and the missing marker or invalid flag before preparation
or reuse. Editable source admission also checks links inside the archive.
The game checks arrival clearance and cargo at travel time.

## Project builds and exports

A [project capture](../src/engine/package/project/snapshot.rs) follows the
ordered members in `places.project.json`. It checks source roles, size limits
and cross-level references. The export includes the manifest and declared
level JSON in `levels/`, Luau modules in `scripts/`, game-mode JSON copies in
`game_modes/` and PNGs in `thumbnails/`. Menu thumbnails must be static
16:9 RGB or RGBA 8-bit images, at most 1280×720 and 4 MiB each. Unrelated
files in the folder stay outside the export.

Keep the original project to continue authoring after a single-level build.

### In the editor

| Action | Input and result |
| --- | --- |
| **Test Map** | Plays a private snapshot including unsaved edits. It [prepares collision and navigation](../src/editor/playtest/prepare.rs) in memory and publishes no archive. |
| **Check project** | Saves and checks the project's editable sources and links without producing a package. |
| **Build Map** | Saves the project and builds the current member beside its source in a normal project folder. |
| **Export complete project** | Saves, checks and exports every member and the exact editable sources to the chosen `.placesmap`. Use this for travel between levels. |
| **Check saved levels** | Requires saved edits. Checks the complete export separately, then each level's sibling output when present, otherwise its member in the export. In a project folder, select a noncurrent row to switch to that member and rebuild it. |
| **Play export** | Imports the last successful output into an isolated player and starts the selected member. Linked play requires a complete package. **Show folder** reveals the output directory. |
| **Recover editable project** | Creates a new source folder from a complete export. Choose a destination that does not exist. |

[Build status](../src/editor/build/status.rs) distinguishes up-to-date,
rebuild required, invalid and unknown results. It shows a reason and reports
the complete archive size on disk separately from decoded entry sizes. Each
physical project record counts once in the size breakdown. The check uses
the last complete export path for the open project, or
`<project-root>/<project-id>.placesmap` by default. Run the check again
after outside edits.

Opening a complete export through **Open Map** creates a
[private working project](../src/editor/build/package_session.rs). Opening alone
leaves the archive unchanged. **Save Map** and **Update opened package** save the
working sources and submit a complete update guarded by the last opened or
successfully updated index. Single-member rebuilds are disabled in this
session. If another writer changed the package, resolve the conflict before
retrying. A cancelled update can leave unpublished edits in the working
copy. Keep it open until you have updated the archive or decided to discard
those edits.

Use **Recover editable project** for a lasting copy of the sources already
in an archive. Choose a new directory outside the private workspace.
Recovery can finish without replacing the open document if it has newer
edits. The [session cleanup](../src/editor/build/package_session/cleanup.rs)
tracks the recovered files and successful saves. It checks the project
writer lock, directory identities, file names, sizes and content hashes at
teardown. If ownership is uncertain, the editor logs the retained location
for inspection.

[Play export](../src/editor/process.rs) starts a separate game process. It
runs `places --import` on the package first, then launches with `PLACES_LEVEL`
set to the chosen member and `PLACES_EDITOR_PLAY=1`. The editor finds the
sibling player or uses `--game` or `PLACES_GAME`. Import and play share an
isolated profile under the editor cache. The profile key includes the
canonical package path, selected member and publication identity. Replaying
the same build can reuse its profile. A changed publication gets a separate
profile, so testing an edit leaves the normal player's installed release
and update rules intact. Newer edits stay in the editor until another build.

### Complete export and recovery

These commands check a saved project, export all members and verify the
archive. Replace the sample paths. Choose an existing writable parent for
the package and a new directory name for source recovery.

```sh
project="/path/to/reading_room"
out="/path/to/exports/Reading Room.placesmap"
./target/release/places-editor compile check-project "$project"
./target/release/places-editor compile export-project "$project" \
  --out "$out" --asset-root "$PWD/assets"
./target/release/places-editor compile verify-project "$project" \
  --package "$out" --asset-root "$PWD/assets" --require-current
./target/release/places-editor compile inspect "$out" --json
./target/release/places-editor compile validate "$out" --json
./target/release/places-editor compile import-project "$out" \
  --out "/path/to/Reading Room Sources"
```

[Distribution](../src/map_compiler/distribution.rs) plans each member once.
It first checks the existing complete destination. On Unix, it can also
reuse a verified single-level build beside the member source after taking
a link-safe snapshot. When all members and editable sources match, the
complete archive stays in place. Otherwise, the compiler sends newly prepared
records and verified reusable compressed entries to a bounded
[disk spool](../src/map_compiler/project_spool.rs). It groups identical
content by SHA-256 under `blobs/<sha256>.record` and assembles the final
archive directly, without creating intermediate member packages.

[Recovery](../src/engine/package/project.rs) starts from a bounded copy
of the selected package and validates its index, source paths, member
identities, records and hashes. The editor's private **Open Map** operation
can recover editable data without loading the original world's installed
models. It rejects embedded assets outside the editable project.
`import-project` and **Recover editable project** use playable source
admission and the selected installation. An ordinary compiled map requires
the original editable source.

Both paths write the exact declared bytes into an owned directory beside
the target. Before publication, the worker rechecks the input file identity
and digest, the recovered manifest, each source hash and the
[complete staged inventory](../src/engine/package/archive/staging/files.rs).
Missing, extra, linked or replaced entries stop recovery. The worker confirms
the named input and checks cancellation before renaming the staged directory
into place. A new occupant at the destination wins and remains intact.
For **Open Map**, per-file identities, sizes and digests pass directly from
the worker to the editor. They stay out of command output and build receipts.

## Command-line contract

Use `places-editor compile --help` for the supported syntax and
`places-editor compile --version` for the compiler identity. Pass the
executable, `compile` and the operation as separate arguments. The CLI
expects UTF-8 arguments. A project argument can be its directory or
`places.project.json`. A source can also be a standalone level JSON file.

| Arguments following `places-editor compile` | Result |
| --- | --- |
| `build <source> [--level <id>] [--out <file>]` | One member or standalone map. Defaults to the level source path with the extension changed to `.placesmap`. |
| `export-project <project> --out <file>` | One complete project package with editable sources. |
| `import-project <package> --out <new-folder>` | Exact editable files recovered from a complete package. |
| `check-project <project>` | Source and link validation without writes. |
| `validate <package>` | Structural, prepared record and dependency checks. |
| `inspect <package>` | Selected manifest and release descriptor, using the entry member of a project. |
| `verify <source> [--level <id>] --package <file>` | Compare one prepared member with saved source and installed inputs. |
| `verify-project <project> --package <file>` | Compare every member and the complete editable source set. |

Only the editor has a previously opened index to guard a package update.
The CLI's `export-project` checks the destination's project identity and
refuses changes made to the file during the job.

### Options

- `--level <id>` selects a declared project member for `build` or `verify`.
  The default is `entry_level`. Omit it for standalone JSON.
- `--asset-root <dir>` selects the installation's `assets` directory
  containing `catalog.json`. It takes precedence over `PLACES_ASSET_ROOT`.
  Use it with build, export, import, project check, validation or verification.
  Metadata inspection reads the package directly.
  [Discovery](../src/engine/paths.rs) checks the executable layout, including
  `Contents/Resources/assets` on Mac and `assets` beside the binaries on
  Windows. Development builds inside a recognized checkout's `target` can
  use the checkout assets. The launch directory is never searched for
  assets. Invalid explicit overrides fail instead of selecting another root.
- `--workers N` budgets CPU work for builds and exports, including nested
  preparation. Use a positive integer. The flag overrides
  `PLACES_TOOL_WORKERS`. If neither supplies a value, the default is
  available CPU parallelism. The cap is 12. Use `1` for serial work.
  Verification uses one worker.
- `--compact` spends extra encoding time on lossless storage for `build` and
  `export-project`. Both profiles compare prop layouts. Compact affects
  storage selection and reuse eligibility, leaving world identity intact.
- `--force` bypasses package, member and navigation reuse for a fresh build or
  export. Destination ownership and validation checks still apply.
- `--require-current` makes `verify` or `verify-project` fail when a report
  shows differences. Without it, a successfully produced comparison can
  report stale output and still exit successfully.
- `--progress auto` redraws on a capable terminal and uses plain progress
  in CI or for redirected output. `--progress plain` logs stages and
  `--progress off` suppresses progress. These controls apply to build,
  export, import and project check jobs. Verification runs with terminal
  progress off. Diagnostics and terminal progress go to stderr.

### Reports and events

The eight ordinary commands accept `--json` for a single result on stdout.
Check the exit code as well. Usage and admission errors can produce
diagnostics on stderr without a JSON result.
A build or export report includes `source`, `out`, `rebuilt`, `reuse_reason`,
`bytes`, `millis`, `warnings`, `fingerprint`, `phases` and `cache_decisions`.
A hit on the entire output returns `rebuilt: false` and a reason. Phase
entries contain `phase` and `millis`. Cache decisions contain `stage`,
`status` (`hit`, `miss` or `bypass`) and `reasons`. Project exports prefix
member stages and warnings with the level ID. The export fingerprint
identifies the project index. The check and recovery commands use the same
report shape with inapplicable package details left at their defaults.

`build`, `export-project`, `import-project` and `check-project` also accept
`--events` in place of `--json`. [Protocol 2](../src/map_compiler/events.rs)
streams newline-delimited JSON on stdout. Each line has an `event` field.

| Event | Data |
| --- | --- |
| `started` | `protocol` (2), `source` and `output` |
| `progress` | `stage`, `elapsed_millis`, optional `source` and `work`. Work is null for an unknown total or contains `completed`, `total` and `unit`. |
| `finished` | `outcome` of `success` with `report`, or `failed` or `cancelled` with `message` |

Event mode suppresses terminal progress. Samples can skip short stages.
The reported source can switch to a member during complete export.
Work totals apply to the current stage. Wait for `finished` even when
the last work counter reached its total. An error before job startup
can produce only `finished`.

Keep stdin open while consuming events. Send a line containing
`{"command":"cancel"}` or close stdin to request cancellation. A read error
or a control line over 1,024 bytes also requests cancellation.

Exit status is **0** for completion, **1** for an operation failure or failed
currentness requirement, **2** for invalid usage and **130** for an observed
interruption. Use the terminal outcome and exit status to decide whether an
operation completed. A lost event stream can prevent confirmation even if an
output exists. Verify the destination before retrying.

### Developer tooling

[Release tooling](../release/package_zip.py) can read method 93 records
through the same bounded Rust reader with
`places-editor compile --debug repack <package> <new-package> <deflate-level>`.
Use an already validated input, a fresh output filename and an integer from
1 through 9. This command takes exactly those three operands. The
[repacker](../src/map_compiler/package_debug.rs) copies the record bytes into
a Deflate archive and prints a JSON timing and size summary. It writes the
new file directly, so a failure can leave an incomplete copy. Use `build`
or `export-project` for verified, atomic publication.

`places-editor --debug` selects the
[editor's developer commands](../src/editor/profiling.rs). Editor options
such as `--new`, `--game` and `--capture-dir` belong to the native application.

## Publication and cancellation

[Publication guards](../src/map_compiler/publication.rs) require a
`.placesmap` filename, an existing parent and a destination distinct from
the editable inputs. An existing destination must be a regular file with
recognizable ownership. A single build checks the map and package IDs.
Replacing an export requires a complete package for the same project. Symlinks,
unrecognized files and conflicting identities fail admission. Select a
different filename to preserve a separate output.

The compiler records the resolved destination and the identity and digest
of any existing file. It writes a temporary file on the destination filesystem
and verifies the encoded entries. Before the final rename it rechecks source
bytes, installed inputs, aliases, the pending-save marker, the destination
and the temporary file. An editor update also checks the expected project
index. The final cancellation check precedes the rename. A new output uses
a no-replace rename, so a file that appeared during the build survives.
Verified reuse also rechecks the live inputs and destination.

A failed or cancelled preparation leaves the previous output intact. Source
saves made before compilation remain saved. If the compiler cannot safely
remove staging after a successful export, the published package remains a
success and the report lists a cleanup warning. Cancellation with retained
files exposes the cleanup details in the editor. Inspect the reported
location before removing anything.

The editor owns one foreground compiler job and submits it to a background
thread. [Job progress](../src/map_compiler/progress.rs) is sampled separately
from Test Map, saved-level checks and viewport preparation. **Cancel** in
the editor or Ctrl-C during a CLI build, export, recovery, project check or
verification requests a cooperative stop. Long reads, hashing, preparation,
navigation, compression, verification and member loops check the request.
Only the CLI installs a terminal signal handler. The editor waits for the
worker's final result when closing, then resolves any unsaved edits. A late
request cannot reverse confirmed publication or verified reuse.

The editor associates results with their captured document revision. It
marks output from an earlier revision and keeps newer edits. **Error details**
offers **Copy log** and **Export Error Log...**. Reopening a failed export
restores its destination for retry.

### Editor receipts

For builds, exports and package updates the [editor job owner](../src/editor/process.rs)
writes the latest success and failure separately to the user diagnostics
directory as `editor-build-success.json` and `editor-build-failure.json`.
Version 2 records `status`, `output`, `scope`, `level`, `document_revision`
and `last_progress`, with a `report` on success or a `message` on failure.
An unexpected worker exit records `unconfirmed` in the failure receipt.
Cancellation leaves both receipts in place. A receipt write error goes to
the log and does not change the publication result. Use verification to
establish whether an output still matches the current project.

### Prepared record validation

[`inspect`](../src/map_compiler/application.rs) reports identity and metadata.
Its JSON adds a `descriptor` with `package_id`, `package_version`,
`places_version`, `project`, `member_ids` and `content_hash`. The hash
identifies the manifest or project index. Changing only the ZIP compression
preserves that identity. Use `validate` to check the actual
records. The [engine CPU reader](ENGINE.md#prepared-package-records) checks
mesh, props, collision and navigation without opening a graphics device.
Validation also checks semantics and the remaining declared entries. For a
complete package it checks every member and reports physical archive totals.

Inspect `dependencies_intact` and `warnings` in `validate --json` output.
Some missing or changed installed dependencies can be reported as warnings
while the archive is structurally valid. Play requires compatible installed
content. Restore the matching assets or rebuild from source against the
intended installation. Never patch the recorded hashes.

`verify` selects the saved level's ID in an ordinary map or complete
project and compares `package_fingerprint` and `current_fingerprint` alongside
release, dependencies and record integrity. It checks stored collision
against the package's own prepared level. Moving a wall in the source can
therefore require a rebuild while the previous package remains intact.
The JSON report includes `id`, `source`, `package`, `current`,
`integrity_valid`, `differences` and `status` (`current`, `rebuild` or
`invalid`). A detached member can match its source while still requiring the
surrounding project for play.

Both verification operations hold the opened archive through the comparison
and check that the same file is still at its path before returning. They
recheck captured source bytes and installed dependencies. A change during
the check can therefore stop verification with an error. Repeat the check
after the writer finishes. For one member, the source check covers its
project manifest, level, attached modules and any game-mode copy. Use
`verify-project` to include other members and project thumbnails.

### Project verification

[`verify-project`](../src/map_compiler/verification.rs) compares the exact
captured editable paths and bytes against the complete export. It checks
shared source blobs once and compares each against all paths using it.
The JSON object contains `members`, `source_differences`, `current` and
`integrity_valid`. Every member and editable source must match for `current`.

Each source difference includes `path` and `kind`. A `missing` path is absent
from the package and an `extra` path is absent from the saved project.
A `stale` record passed integrity checks but contains different bytes.
A `corrupt` record includes an `error` and clears `integrity_valid`. The
human report lists the same paths. `--require-current` prints the comparison
before returning 1 for differences. Unreadable indexes or incompatible
project IDs or member sets can fail admission before a report is available.

## Limits and deliberate boundaries

The editor owns authoring. Compilation, inspection and verification do not
start gameplay. Cargo builds and checks do not compile full maps.

The [player entry point](../src/main.rs) also dispatches two read-only
geometry tools. `places --check-geometry` runs the
[checker](../src/map_compiler/geometry_check.rs) and `places --repair-geometry`
produces a repair plan. Neither changes authored levels or publishes a map.

The checker re-exports [`dispatch_cli`](../src/map_compiler/geometry_check/cli.rs)
for the player. [Editor Safety](../src/editor/safety.rs) calls the checker
directly. Both use the same collider, joint, opening, perimeter and surface
checks and [findings](../src/map_compiler/geometry_check/findings.rs).

The checker labels colliders from solid spans and compares them with the
engine's collision shapes. It checks directed slices in their wall frame,
including the orientation of each run. It reports a missing rectangular cut as
`opening-unused` and a clipped one as `opening-partial`. Both are warnings.
They leave the opening, pane and blocker unchanged. For curved walls the
checker projects boxes onto each inner, centre and outer chord. The intervals
must cover the full span from base to roof. The separate coarse-curve warning
compares the polygon with an ideal arc.

## Reference

- [Compiler API](../src/map_compiler/mod.rs) and [build preparation](../src/map_compiler/build/mod.rs)
- [Typed jobs and verification](../src/map_compiler/job.rs)
- [Command-line options and reports](../src/map_compiler/application.rs)
- [Source preparation](../src/map_compiler/source.rs)
- [Project build planning](../src/map_compiler/project.rs)
- [Complete export and recovery](../src/map_compiler/distribution.rs)
- [Verification](../src/map_compiler/verification.rs)
- [Package manifest](../src/engine/package/manifest.rs)
- [Package reader](../src/engine/package/world.rs)

See [ARCHITECTURE.md](ARCHITECTURE.md) for the end-to-end flow and
[EDITOR.md](EDITOR.md) for the authoring side of the same build.
