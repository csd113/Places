# Places Editor

In Places 0.15.0, choose **Build/Edit Levels**, then **New Map**. Give the project a
name and choose a parent folder. The starter is a six-metre room with a floor,
ceiling, four joined walls, a light and a player start. Switch **Neutral
inspection** to **Authored lighting** to check what the light actually reaches.
Choose **Test Map** to walk inside and **Esc** to return. Save the source before
sharing the playable export.

For a map brief, an example prompt and instructions for operating this editor
through its visible controls, see the [agent guide](https://github.com/csd113/Places/blob/0.15.0-dev/docs/ai-levelbuild-doc.md).

**Tools** (Cmd/Ctrl K) searches commands. Type a task like *wall*, *script* or
*Prop Hunt*. Tab and Shift Tab step through visible controls. Enter activates
the focused control. Start with [Basic and Advanced](#basic-and-advanced-authoring),
[room tools](#basic-authoring) or [projects and recovery](#complete-projects-and-source-recovery).
For a complete example in a source checkout, see the
[build and play walkthrough](ARCHITECTURE.md#one-walk-through-the-whole-system).

| To do this | Choose |
| --- | --- |
| Walk through unsaved changes with live lighting | **Test Map** |
| Start at the camera or a floor you select | [**Play Here**](#spawn-and-test-here) |
| Save all edited levels and scripts in a project folder | **Save Map** |
| Check project sources and links without a build | **Check** |
| Save and compile the selected level for the player | **Build Map** |
| Include all levels and their editable sources | **Project/Export → Export complete project** |
| Replace the complete package you opened | **Update** |
| Keep its editable sources in a new folder | **Recover editable project** |

## What belongs to the editor

Choose **Build/Edit Levels** from the game menu or run the editor
directly. During a game handoff, `--notify-ready` writes `ready` on its own
line to stdout after the editor initializes its window, renderer and tools.
Diagnostics then go to stderr. A direct launch needs no handoff arguments.

The editor owns documents, undo history, selection, panels, numeric input,
preview jobs, the embedded test session and the player handoff. Both adapters
call the shared [Rust compiler](MAP_COMPILER.md#command-line-contract) in the
editor process. The graphical editor starts a background job. The terminal
command enters the compiler before initializing SDL or the renderer.

[`Document`](../src/editor/document.rs) keeps both the authoritative raw JSON and
a typed [`LevelDef`](../src/engine/level/mod.rs). One command path validates edits
to the source before they enter history. Editing a supported field leaves
unrelated extension data and omitted defaults intact. Each member level keeps
its selection, history and saved state when you switch levels. Undo and Redo
check references in both directions, including links from unchanged members.
If a history step would remove a destination that another level now uses,
change the referring exit or elevator link first.

In the [editor tree](REFACTOR_TREE.md#editor), [actions](../src/editor/actions.rs)
route commands, [field edits](../src/editor/actions/fields.rs) and
[modal input](../src/editor/actions/modal.rs). Interactive [tools](../src/editor/tools/)
keep transient controller state. Authoring builds a [candidate](../src/editor/authoring/draft.rs)
and [applies it](../src/editor/authoring/apply.rs) through the document.
The [music box placement preset](../src/editor/document/physics_placement.rs)
belongs with placement eligibility. The game owns [playback](../src/game/session/audio/christmas.rs).

[Focused edits](../src/editor/focus.rs) check locks first. An exact match of
the raw collection preserves every protected record, including duplicates.
When a collection changes, the editor counts each protected value before and
after the edit so reordering cannot conceal a removal.

The [visible layout](../src/editor/ui.rs) retains one set of controls and
vertices until geometry, contents or interaction state change. Pointer press
and release must address the same enabled command, selection and target at
the same edit revision. Disabled controls explain the prerequisite. Keyboard
activation and native inspection resolve the same semantic command IDs. A
floor picker temporarily exposes only its unobscured scene area. The event
loop can wait when idle and continues polling live previews, uploads, tool
jobs, simulation and capture while they have work.

The editor's own source is under [`src/editor/`](../src/editor/). The shared
engine is under [`src/engine/`](../src/engine/); normal editing does not start
the game's frame loop.

## Saving and building

The [build coordinator](../src/editor/build/mod.rs) submits work through
[in-process compiler jobs](../src/editor/process.rs), polls for completion and records the
published result. It owns [operation feedback](../src/editor/build/feedback.rs),
[status](../src/editor/build/status.rs) and [package sessions](../src/editor/build/package_session.rs).
[Project commands](../src/editor/projects.rs) manage the open project and
member changes. Durable source edits still pass through the document.

In a project folder, **Save Map** (Cmd/Ctrl S) saves all edited levels and
scripts. Returning an edit to its saved value clears the corresponding dirty
state. Closing, creating or opening another map with pending edits offers
**Save**, **Discard** and **Cancel**. A refused save keeps the edits open.
In a [temporary package session](#complete-projects-and-source-recovery),
Save also requests an update of the original archive.

The [save transaction](../src/editor/document/save.rs) holds a project writer
lock while it checks the manifest, visited sources, scripts and cross-level
references. It stages the changed files together. This includes new mode
copies and any requested manifest, member or thumbnail change. An ordinary
scene save leaves the manifest bytes alone. One file uses atomic replacement.
A multi-file save uses a single [journal](../src/editor/document/save/staged.rs)
and advances savepoints only after publication and verification.

If another editor is saving, wait for it to finish. If the files changed
outside the editor, reconcile the conflict before retrying. After an
interruption, reopen the project in Places Editor. It verifies the pending
transaction before restoring the previous files. If it cannot establish their
identity, keep the project, journal and staged files together and read the
reported conflict. Do not remove a lock or staged file to force a save.

**Check** saves and validates the project, including members and links,
without writing a package. **Build Map** saves and compiles the selected
member beside its level source. For a saved project the equivalent command is

```sh
places-editor compile build "<project>" --level <id> --out "<sibling.placesmap>"
```

The compiler prepares one world per level for all real-time lighting
qualities. See [build progress and cancellation](#build-progress-and-cancellation)
for how to check the result and [complete export](#complete-projects-and-source-recovery)
to include linked levels and editable sources.

After a successful build, choose **Open Map Folder**. In the standalone player,
select **Explore → Import file** and open the resulting `.placesmap`.
Check final lighting and [LAN play](GAME.md#lan-play) there.

**Test Map** and **Play Here** use the same snapshot as the script checker,
including unsaved script buffers. The [preview worker](../src/editor/viewport/preview.rs)
prepares the scene. [Playtest preparation](../src/editor/playtest/prepare.rs)
creates a [disposable session](../src/editor/playtest/session.rs) without a
package or a player profile. [Play Here](../src/editor/playtest/play_here.rs)
supplies a temporary pose. The [viewport](../src/editor/viewport/test_runtime.rs)
owns the renderer handoff. Press **Esc** to discard the simulation and return
to your edits.

The [worker](../src/editor/viewport/preview/reuse.rs) captures the visible
scene, materials and asset inputs. It keeps one previous build within its
budget and can borrow a larger build while the viewport displays it.
The budget includes scene and dependency keys. If those keys alone exceed
the limit, the next geometry request starts fresh.
It checks for a complete match and handles lighting updates. For a changed
scene the [engine](../src/engine/render/cpu/preview_cache.rs) checks
the mesh and prop dependencies before reusing any part. Opening a document
rechecks assets even over a resident lighting draft. The worker compares
the decoded file contents of packed models and appearances, including
the electrical panel's moving parts and conduit models. A fitted escalator
can be reused only while its source model still matches. Edit shows
a placed magazine as a static model. Test gives the pickup to gameplay
when the starter pistol is enabled.

## Map presentation locks

**Project/Export → Map settings** has two independent map locks.

- **Visual style: map lock** — `unlocked`, `Standard`, `CRT`, `Legacy` or `VHS`.
- **Texture filtering: map lock** — `unlocked`, `Low`, `Medium` or `High`.

Choose `unlocked` to respect the player’s preference. Choosing a specific
style or filtering quality locks that setting for the map. The editor saves
`LevelDef.presentation` in the level and the compiler includes it in the manifest.

The editor does not change the player's `settings.json` when these fields are
edited or applied. Quick Test resolves the same map policy and player setting as
the game, and returns the editor renderer to its own Standard/High baseline when
the test stops.

## Handoffs in plain language

```text
editable JSON -> Document validation -> engine LevelDef
      |                                      |
      | Save                                 | Build
      v                                      v
project sources                     Map Compiler preparation
                                             |
                                             v
                                      .placesmap package
                                             |
                                             v
                                    game import and load
```

The editor is where a person changes the source. The compiler is where that
source becomes prepared records. The game is where a package becomes a visit.
Keeping those steps separate is what lets an author preview quickly without
changing what a released package contains.

## Reference

- Editor entry point: [`src/editor/mod.rs`](../src/editor/mod.rs)
- Document and save/build methods: [`Document`](../src/editor/document.rs)
- Map settings fields: [`fields::map`](../src/editor/ui/components/fields.rs)
- Preview and Quick Test: [`src/editor/viewport/`](../src/editor/viewport/) and
  [`src/editor/playtest/session.rs`](../src/editor/playtest/session.rs)
- [In-process compiler jobs and player handoff](../src/editor/process.rs)
- Map presentation resolution: [`src/game/presentation.rs`](../src/game/presentation.rs)

See also [architecture](ARCHITECTURE.md), [engine](ENGINE.md),
[game](GAME.md) and [compiler](MAP_COMPILER.md).

## Day-to-day reference

Run `places-editor` with the external `assets/` payload described in
[INSTALLATION.md](INSTALLATION.md). First-person quick testing runs entirely
inside the editor. Use `places` to check exported projects. Compiling the applications requires no maps.

```sh
/path/to/places-editor /path/to/project
/path/to/places-editor --new /existing/parent/my-room
/path/to/places-editor /path/to/project --level entry
/path/to/places-editor compile check-project /path/to/project
```

With an existing project, `--level` opens the exact member before the
editor queues the first preview. The project keeps its default entry.

All tools share installation/user-path resolution and preserve the launch
directory. Use `--asset-root` or `PLACES_ASSET_ROOT` for assets.
Open a project literally named `compile` with `./compile`. Package play
can use a separate player path (`--game` or `PLACES_GAME`).
The embedded test does not launch that executable.

**New Map** (Cmd/Ctrl N) asks for a name, then a parent folder. The editor
shows the stable ID before you choose the folder. For example, **North Hall**
creates a new `north_hall` folder with `levels/north_hall.json` and keeps
**North Hall** as the project name, scene name and menu title. **Project/Export >
Add level** uses the same name and ID rules inside the open project.

The input starts focused. Tab and Shift Tab move between the field and buttons.
Enter confirms the field or activates the focused button. Escape or Cancel leaves
the project unchanged. Use up to 96 printable ASCII characters with at least
one letter or digit. This matches the editor font and ID limit. Outer spaces
are trimmed. The ID uses lowercase letters, digits, underscores and hyphens.
Other permitted characters become underscores. Unsafe filenames, duplicate
IDs and occupied destinations are refused before saving edits. Changing the
menu title later leaves the ID and source path intact.

**Open Map → Project folder** opens a project containing `places.project.json`.
For a standalone `places-level` revision 1 JSON file, choose **JSON map or
.placesmap** or **Paste map file path**, then confirm a new project folder.
The editor keeps the source bytes and stable ID, leaving the original alone.
The default destination is under the user's `projects/` folder. The command
line option `--new` also requires a new path.

To bring a standalone map into an existing project, use **Project/Export →
Import JSON map**. A new member uses `levels/<id>.json`. Check the ID and
destination if the editor reports a collision, including a difference only in
letter case. The import checks installed assets, destination markers, carried
flags, elevator links and script references before publication. Open or
recover the owning project for a map that depends on external modules.
See [package recovery and updates](#complete-projects-and-source-recovery)
for the two ways to work with a source-bearing archive.

### Keyboard and pointer controls

| Control | Action |
| --- | --- |
| Left click geometry or a scene row | Select and show bounds or axes |
| Right drag / middle drag / wheel | Orbit / pan / zoom |
| Hold right mouse + W/A/S/D/Q/E | Fly forward/left/back/right/down/up |
| F or Frame | Frame selection, or the scene if nothing is selected |
| Numeric fields / adjacent minus and plus | Set position, dimensions, yaw, prop pitch/roll and uniform scale |
| Arrows / Page Up, Page Down | Move selection on X/Z / Y |
| R / plus, minus | Adjust yaw / width or scale where supported |
| Grid / Snap / Step | Show metre grid, enable snapping, cycle transform step |
| Cmd/Ctrl S, Z, Shift Z (or Y), D | Save, undo, redo, duplicate |
| Delete / Backspace | Delete, provided semantic references remain valid |
| Cmd/Ctrl N, O, B, P | New, open, build, first-person test in editor |
| Cmd/Ctrl K, Cmd/Ctrl Shift M | Search commands, switch Basic and Advanced |
| Esc | Return from testing, cancel placement/numeric entry, or close a popup |
| Tab / Shift Tab, Enter | Focus next/previous visible control, activate focused control |

Click a value, use Cmd/Ctrl A to clear it, Enter to apply, Esc to cancel.
While a field has focus, text and numeric editing take priority over scene
shortcuts. A click must begin and end on the same enabled control with the
same selection, record and document revision. A keyboard command in between
cancels the pending click. Release the right or middle mouse button to stop
camera motion, including over the progress panel.

Placement, navigation endpoints, room selection, circuit painting and floor
picks take the next relevant scene click. That click cannot also start a
wall drag. **Esc** cancels the current pick or closes the active popup first.
Starting an unrelated editing command disarms a pending pick. Grid, Snap,
Step and workspace changes can leave it active. Read the prompt before
clicking again. Wait for the current preview before selecting geometry.

The 3D grid has one-metre spacing independent of the snap step. Its height
follows the placement start, then a selected room floor or wall base, then
the walkable surface at the camera target, with zero as the fallback. The
editor clips the grid to the visible workspace and fades distant lines.
Rooms and rectangular walls use minimum-corner coordinates and axis-aligned footprints. Their
quarter-turn rotation swaps dimensions about the centre and displays zero yaw
afterwards. Unsafe rotations of profiled/per-face/opening data are refused.
Prop Y is relative to the room base. All scale fields change uniform scale.
Choose an asset tile, then use **Place**, **Apply** or **Replace**. Use Scene to
search and page through objects. The preview worker applies the compiler's
fixture alignment, ceiling decal snap and trim preparation to a working copy.
The renderer hides ceiling faces from above and shows their textured underside
from inside. The ceiling mesh, collision and exported world stay intact. Switch the footer from **Neutral inspection** to **Authored lighting**
to view shadows, material response and atmosphere. The **Lighting** control
cycles Low, Medium, High and Ultra independently of the player settings.
Test Map uses the same [lighting engine](ENGINE.md#real-time-lighting).

### Build progress and cancellation

One job runs at a time. Save is unavailable during compilation.
Further edits remain in memory. The footer identifies the job and current
stage. Elapsed time covers the job. Counts and percentages measure the
current stage when a total is available. The job retains the project,
member, destination and revision it started from. Editing during a build
leaves newer work dirty even after the saved version succeeds.

**Details** identifies the selected member or complete project and reports
stage progress and reuse. **Cancel build** requests cooperative cancellation
through the worker's own context. It stays active until the worker retires.
The worker's typed result confirms success, reuse, cancellation or failure.
A stopped job preserves the previous output before publication. If publication
already succeeded, a late cancel cannot turn it into a failure. Source files
saved before compilation stay saved. **Stop** for package play instead asks
the separate player to exit.

The editor records the last successful and failed builds separately in the user-data
`diagnostics/` folder in `editor-build-success.json` and
`editor-build-failure.json`. Each receipt includes the observed job
progress and the compiler result or failure.

After a save, build, export or package update fails, open **Error details**
in the footer. You can return to the diagnostic after editing or dismiss it
when resolved. Numeric and project errors also appear beside the active
value for correction. For compiler failures **Copy log** copies a text report and
**Export Error Log...** opens the system save dialog. Choose a new `.txt`
filename. The editor refuses to replace a file. Cancelling keeps the details
open. The report uses the displayed failure, its last compiler update and
relevant diagnostics captured for that job. Nothing is sent automatically.

**Project/Export → Check saved levels** requires saved changes. It checks the
complete export separately. Each member row checks its sibling package when
present and otherwise the member in the export. Read the reason for an
outdated, missing or invalid result. In a project folder, select a member
that needs rebuilding to switch to that level and build it. Single-member
builds are unavailable in a temporary package session. The
size breakdown counts each physical record once after ZIP decoding, before
internal codecs. It does not measure installed cache size or runtime memory.

Use **Play export** to run the last successful package in a separate player.
Choose **Show folder** to locate that output. Newer edits are still in the
editor. Finish or cancel the job or stop the player before leaving the project.

### Workspace and catalog

The authoring camera and picking use the full drawable. The renderer clips
scene rasterization inside opaque docks when no neighboring pixels are needed
by antialiasing, refraction, bloom or display effects. Quick Test and captures
use the full frame. The preview worker takes ownership of the filtered draft.

The workspace has three left-dock tabs: **Build**, **Assets** and **Lighting**.
Build exposes Room, Wall, Door, Stairs and Doorway opening, with a catalog to
apply materials to the selected surface. Assets browses props, materials and
built-in doors. Lighting browses fixtures and opens the circuit tools. The dock
and contextual choosers use the same actions. Clicking a tile or pressing Enter
on it chooses the asset. Search, theme changes, paging and choosing preserve the
source, Undo and placement drafts. To act on a choice, use a button below the
tiles. The controls show the target or a prerequisite.

- **Props** has **Place** for a new prop. Point at a visible floor to preview
  it, click to place it or press Esc to cancel. **Replace** changes an
  eligible selected prop. Built-in mechanisms use their own placement tools
  or complete presets. **Physics** opens the prop physics controls.
- **Materials** has **Apply** for the selected surface. Assets > Surface and the
  room's Material chooser let you switch between the floor and ceiling. A wall
  face chooser applies to that face and offers **Inherit wall material**.
- **Lighting** and the fixture chooser have **Place** to start pointer
  placement. Click a room floor for a ceiling housing or a solid wall face for
  a wall fixture. **Apply** changes the fixture family on a selected light at
  its existing position. Use **Mount to surface** to preview a new carrier
  before applying the change.
- **Doors** has **Place** to fit a chosen slab style to a wall or doorway, and
  **Apply** to change the selected door's style. Complete exit-door and shutter
  presets have **Place** at the view centre.

Finish or cancel an active placement before starting an asset action. A
successful edit adds one Undo step. Focus the search field to filter, then
use the theme and paging controls. The wheel pages in the catalog and zooms
in the scene. Tab to a tile and press Enter to choose it. A missing preview
image leaves a valid asset selectable. Model previews use the installed
mesh, textures and tint. Only visible artwork is requested.

The right dock shows only the selected object's relevant dimensions, material,
prop pose, light power/range/RGB/mount, or door style/swing. **Advanced** shows
remaining pose fields and specialized settings. **Exact transform** opens the
validated precision sheet. **Tools** in the top bar includes
geometry, surface grime, reuse, components, attachments, scripts, navigation,
circuits, safety and project export. **Scene** opens a searchable, paged object list;
**Layers** retains hidden/locked/isolation controls. Neither competes with the map
as a permanent object list. Tabs, catalog presentation and Advanced disclosure
preserve unfinished placement drafts and do not create document history.

**Open Map Folder** opens the selected project map source's actual parent folder.
When a source-bearing `.placesmap` is open, it opens the folder containing the
original package instead of the temporary editable workspace. It is unavailable
without a map, and a missing or moved source, package or folder is reported
instead of opening an unrelated directory.
The footer contains grid, snap, step, view mode and feedback. **Help** holds
the longer shortcut guide. A mint outline identifies keyboard focus. Hidden
Advanced controls lose focus. These native controls do not imply screen-reader
support.

### Christmas props

Christmas snow globes have contained snowfall at close range. Enable Physics
on a globe or gingerbread house in Object settings to make it carryable.
A hard drop fractures it on impact, while a gentle placement leaves it intact.
Each level can contain up to 512 movable physics props. Broken bottles,
gingerbread houses and snow globes share a separate 20-piece reserve. Their
fragments cannot be picked up. New breakups retire the oldest complete debris
as needed, leaving the broken original hidden until reset. Transient pieces
are cleared when the test ends. An authored Physics reset group restores the
original intact item. Saved game checkpoints restore
broken props intact at their authored poses. If that collider would overlap
the saved player, the checkpoint is refused and the previous save is kept.
Move clear of the prop's original placement and try again.

On a Feltling, Object settings → Elf outfit changes only that placement's
hat and collar. Turning it off removes the opt-in. It does not change the
native creature's movement, routes or behavior.

## Quick Test

**Test Map** (Cmd/Ctrl P) prepares a private snapshot of the current level
and current unsaved script buffers. It stays in the same native editor window,
uses the shared player movement, collision, doors, item physics, triggers,
navigation and script VM, and never runs the game executable, saves source,
or exports a package. **Play Here** offers the current camera
(Cmd/Ctrl Shift P) or a visible floor pick; both validate standing height and
body clearance without changing the authored spawn. Authored spawn testing
also refuses an obstructed spawn instead of silently moving it.

Quick Test uses the [player hand layer](ENGINE.md#runtime-systems) and
[interaction cues](../assets/audio/README.md#player-interactions). To
check an attachment, pick up a narrow prop and then a wide one, turn,
and try dropping or throwing each. With the starter pistol equipped,
fire and reload to check the support hand. Authored mannequin carries
fit to the item after resolving the authored socket. Test player-to-actor
handoffs in standalone play. The internal `hc_` finger masks require no
map setting or extra animation component.

WASD moves, mouse looks, Space jumps, Ctrl crouches, E uses/picks up/drops,
left click throws a held item, F toggles the flashlight, and F1 requests authored guidance. Script instructions use a readable paged card: Page Up/Page Down browse and Enter continues. Quick testing queues up to 16 instruction messages; completed outcomes stay visible until Escape. Escape, Stop,
focus loss and closing discard the temporary simulation and release input/audio.
Preparation uses the existing single cancellable preview worker and reports its
stage. Test prepares the playable actors and eligible spawn templates with
the preview's asset cache. Editing retains its separate template picker.
The worker can retain one set of static collision, navigation and placement
warnings up to 16 MiB when memory allows. It compares the complete prepared
test snapshot, including unsaved scripts. A repeat still checks gameplay
and routes and creates fresh actors, physics and audio. The spawn or
Play Here position is checked for each test.
Restarting in the same world resets playback and updates the acoustic
obstacles from the reset simulation. Cancel rejects obsolete responses.
If the Document is still resident,
the editor can keep that scene. When Test unloads the scene, the editor
installs a complete preview before accepting another lighting-only update.
Selection, editor camera and undo history remain authoring state.

Use **Authored lighting** to inspect the current editing view. Run **Test Map**
for gameplay, including switches and flicker. Use the player to check the
exported project with its full geometry, scripts and transitions.

Quick test supports ordinary doors, player item pickup/drop/throw, authored sound
emitters/actions, scripts, triggers, navigation agents and weather commands.
Cross-level travel, persistent checkpoints, player forms, ragdolls/mannequin pin
games, actor carry/use assemblies and complete world reset require testing the
exported project in the player. Encountering these operations stops quick testing
with a visible diagnostic.

Test Map shares the [player's audio rules](GAME.md#listening-in-a-place) for
room acoustics, ambience, music, footsteps, swimming, pickups, impacts and
doors. Its preview mix uses Master 0.8, Ambient 0.6 and the player's Music
preference. A switch that changes a light clicks at its own position. Fixed
ducts supply HVAC hum automatically. Authored sound emitters keep their
source identities, spatial settings and stop
controls. Returning to editing clears all Test audio. The sound chooser's
quiet three-second preview remains separate. Use the player to check the
complete export.

## Developer diagnostics

The [compiler event protocol](MAP_COMPILER.md#reports-and-events) is available
through `places-editor compile`. The graphical editor receives progress and
results directly from the Rust worker.

`--capture-dir /existing/directory` enables numbered F12 framebuffer captures
without overwriting existing files. Keep diagnostic images separate from map
assets. The [native verifier](../src/editor/verification.rs) runs only with
`--verify-script /absolute/script.json`. The JSON names an absolute `output`
directory and a list of 1 to 256 `actions`. Each step contains an `action`
and an optional `delay_ms` of at most 30,000. Steps use the ordinary editor
event handlers. A `checkpoint` records the current frame's controls and document
state. Use `wait_idle` for preparation and jobs or `wait_test` to require a
running Test Map session. Inspect `runtime.active` and `runtime.preparing`.

### Addressing a visible control

Read `visible_controls` in the checkpoint. Each row exposes the command,
region-qualified `id`, optional `target`, label, role, value, unit, enabled
state, reason, bounds, centre, focus and shortcut. A `control` action uses
the command or ID as its `action` and clicks the centre of one matching
control. A unique visible command works on its own. If several rows match,
choose the ID and target from the intended row. Hidden, covered, disabled,
ambiguous and stale requests fail before the click.

For example, open **Project/Export → Levels** with `project.levels`. If the
visible **Receiving** row has `command` equal to `project.switch` and
`target` equal to `receiving`, use the following action in that step.

```json
{"kind":"control","action":"project.switch","target":"receiving"}
```

For operations tied to a particular document, copy any needed `project`,
`member`, `revision` and `selection` preconditions from `context`. If
`context.draft.key` is present, pass its string as `draft` to require the
same active form owner. This matters when **Next record** changes the
opening being edited while the carrier wall and revision stay the same.
For instance, an `author.field` target such as `/width` can recur on several
openings. The draft key distinguishes them. `author.preview`, `author.apply`,
`author.delete` and `author.remove-pane` carry the form target directly.
Copy session handles from the current checkpoint. A draft key identifies
the owner and, in an authoring catalog, the field being chosen. It does
not compare the text currently typed.

`context.tool` distinguishes navigation start and goal, circuit painting and
preview, elevator placement and linking, escalator modes and Prop Hunt floor
picking. When available, `context.tool_target` identifies the switch,
elevator or team slot. Inspect `focused`, `focused_target`, `input` and the
checkpoint's `diagnostics` before retrying a rejected action. These fields
describe native editor state and do not provide a second editing API.

### Measuring editor work

The native verifier records per-action handler and idle-wait milliseconds
in `timings.jsonl`. Use `places-editor --debug profile PATH_TO_ISOLATED_PROJECT`
for reversible in-memory transform and history measurements.
`places-editor --debug responsiveness PATH_TO_ISOLATED_PROJECT` additionally
measures cold and warm picker operations, thumbnail preparation, safety scans,
preview preparation and exact transform restoration. It compares cached and
uncached results across themes, types and queries. These CPU measurements
exclude GPU upload and input-to-present latency.

For native performance evidence, `places-editor PROJECT --performance-test`
requests Immediate presentation and removes the normal loop delay. It refuses
a surface that cannot select Immediate. Set `PLACES_LOAD_TRACE` to a fresh
JSONL path for frame intervals, successful presentations, actual mode,
physical drawable, focus and the SDL-reported refresh rate. Run outside
compilation and capture work. Confirm that display pacing is uncapped before
drawing throughput conclusions. Startup and action timings measure latency.

For an explicit CPU authoring comparison, run
`places-editor --debug document-session /absolute/isolated-project LEVEL_ID`.
Use a disposable copy: the probe edits, exercises 64 retained revisions,
saves and reopens that copy. It reports individual wall move/resize, available
door/light transform, material, undo/redo and switch timings with exact source
restoration checks. Unsupported candidate operations are reported as not run.
It loads the installed asset catalog, opens no window and prepares no package.
It is never invoked by ordinary tests or CI. Native UI and resource lifetime
checks remain separate explicit verification scripts.

`PLACES_LOAD_TRACE` plus `PLACES_VERBOSE=1` enables the opt-in `editor-edit`,
`editor-history`, `editor-validate` and `level-validation` stage lines.
Use these diagnostic runs for attribution; collect matched quiet runs for
reported latency. Verification checkpoints expose the requested/accepted preview
generation and active/pending state. Diagnostic builds also report worker source
image ownership and model storage; shared image/cache figures overlap live owners
and must not be summed. OS RSS and private commit remain separate measurements.

## Basic authoring

In **Build**, use **Room**, **Wall**, **Door** and **Opening** beside the
viewport. The **Advanced** workspace calls the last tool **Doorway opening**.
Choose a fixture in **Lighting** and use **Place**. **New Room** starts
with a draft next to the selected room. Check the footprint and ceiling
height in **Preview**, then **Apply**. The gold edge handles let you
[resize the room](#basic-and-advanced-authoring) in place.

The starter room already has perimeter walls. To enclose an open room,
click its floor and choose **Add perimeter walls** in Properties.
For several rooms, choose **Select rooms** in Properties with a room or
nothing selected. Click floors to toggle the mint outlines and checkmarks.
Use the room rows and their floor elevations to reach stacked floors. Choose
**Add perimeter walls** once, then **Done selecting** or Escape to return to
object editing. Undo and Redo cover the whole addition. Clicking again with
the same selection leaves history alone.

The editor follows the selected room edges at their authored grid positions.
It omits only the shared stretches on each floor. Unselected neighbours stay
outside the outline. Walls inherit the map wall material and use the manual
tool's thickness. Each wall starts at its room floor, with the local height
or pitched ceiling profile. Existing dividers, doors and windows stay in
place. The tool leaves breaks between wall pieces and short end gaps open.
Use **Wall** for any intentional infill. Each new wall can be moved, split,
resized or finished separately.

### Straight and diagonal walls

Choose **Wall**, click the start on the floor, move the pointer to preview
the footprint and click the end. Draw in any direction. The preview gives
the length, angle and current snap. Hold **Shift** to release grid, axis,
endpoint and edge snaps. A new wall defaults to 0.20 m thick and follows
the room's ceiling profile.

For a precise run, search Commands for **New wall by endpoints / angle**.
Enter start and end X/Z in metres, or supply a length and heading from
the start. Zero degrees points along +X and 90 degrees along +Z.
Use the floor's world Y as the base and leave height blank to follow
that storey's roof. Enter a height for a fixed distance above the base.
Select a wall to adjust its endpoints. **Reverse wall** swaps direction
while keeping each finish on the same physical face.

Dragging a plain rectangular wall's endpoint off axis converts that wall
in one undo step. A wall with openings must stay on its axis. Keep the
opening on a straight axis section and join the diagonal beside it.
[Directed walls](ENGINE.md#directed-walls) can have their own side and
end materials, shine and trim.


When the segment follows a room floor edge, the intended wall face is placed
flush with that edge and the authored thickness stays inside the room; a line
inside the floor stays centred. One wall may span adjoining rooms on the same
floor, so a room boundary does not force a split. A right-angle joint extends
the new end through the perpendicular wall's thickness, closing the outer
corner without changing either thickness. Enable **Chain** to keep clicking
connected segments; Escape ends the unfinished segment. Completed segments each
have their own undo step. Click a wall to select it, then drag its body across
the floor, or drag its mint Start/End handles to lengthen or shorten it. Dragging
a body near a floor edge snaps its nearest face to that edge. The opposite
endpoint remains fixed. Axis handles and Move / exact size remain available for
precise edits. Changing the snap step leaves placed walls in position.

**Opening** cuts a passage through a wall. **Door** fits an
interactive leaf into an existing doorway, or creates the opening and leaf as one
undo step. Point at the intended wall face; the preview shows the result before
the click. For a ceiling fixture, choose it in Lighting, select **Place**, then
click the room floor below the intended position.
Open **Arches** in Build and choose a wall opening **with straight sides** or
**from floor**. Both have a crown 2.20 m above the wall base. The first is
1.60 m wide and the floor-start arch is 2.40 m wide with zero straight-side
height. The curve uses angled faces sized to the arch. Point at a clear wall
face and click when the preview is in place.
Use **Doorway opening** for a rectangular passage or **Door** to fit a leaf.

For numeric placement, select an editable straight wall first. In
**Build > Arches**, Tab to **Arch**, **Floor arch**, **Doorway** or **Door**
in the selected-wall row, then press Enter. The field starts at the wall
midpoint. Enter the **world X or Z** shown for the wall's long axis, in
metres. The normal wall-face checks apply, including the 0.1 m end margin
and opening clearances. Target an existing rectangular doorway with **Door**
to fit its leaf. Enter applies the edit as one undo step. Escape cancels.

Escape or focus loss cancels a placement/drag. Use the Add action again to repeat.

Wall edits retain automatic trim, carry nearby leaves, wall lights and decals,
and rebase opening offsets when moving the start endpoint. Shrinking through an
opening, severing a wall junction or moving an ambiguous elevated fixed prop is
refused with an explanation. Room edge stretching keeps its existing attachment,
shared-boundary and support checks. Trim is regenerated by the shared preparation
path; these previews do not alter source or create history steps.

**Layers / focus** hides architecture, props, lights or gameplay guides.
Isolation keeps a room and its contents, or a wall and its nearby fittings, with
floor/ceiling carriers for context. Visibility/isolation is session-only; Show all
restores it. Selected-object locks persist through save/reopen and undo/redo.
Locked objects can still be selected/framed, and block indirect attachment edits.

### Zombie Horde economy

Open **Game Modes > Zombie Horde > Economy**. Set **Points per kill** to
change the 100-point default for a direct player kill. Companion kills count
toward the round. A new run starts at zero points.

Use **Add wall switch** to place a switch at the viewport centre, or **Choose
switch** to select an existing unassigned Wall Light Switch. Select **Ammo**,
**Healing**, or **Friendly robot**, then set **Price (points)**. Use the normal
**Move** tool to mount the switch. Ammo switches require the starter pistol
under **Game Modes > Tools**. Disabling Horde clears its reward assignments.
Undo restores the assignments and mode settings.

Aim at a switch to see its price and press **Interact** to buy. Each ammo
purchase adds up to ten spare rounds for the buyer, leaving the loaded
magazine unchanged. The starter load is ten loaded and ten spare. A full
120-round reserve refuses another purchase without charging the player.
Healing restores missing health. A friendly
robot spawns in clear space near the buyer and helps fight zombies. The game
charges only for rewards it can deliver, and a second robot purchase is refused
while the current robot lives. It starts with 100 rounds and falls when it runs
out, dies from damage or reaches 120 seconds. Its body stays for 60 seconds
from ragdoll activation, including after a replacement purchase. Use the
packaged game to check ragdoll behavior.

Open **Local Multiplayer** from the pause menu to host the current Horde map
for up to three guests. Reserve space for four players, at least one zombie
and the robot if enabled. Everyone sees the same doors, zombies, rounds and
barricades. Each player has a separate balance, health and ammunition.
The group shares one active robot. The host can carry and repair barricade
boards. After everyone dies, a retry restores the original barricades and
begins a fresh run for the group.

### Zombie Horde progression

Set **Seconds between rounds** on the Zombie Horde page. The value accepts
fractions from 0 through 3600 and travels with the saved mode. It covers the
entire wait from the final defeat to the next spawn attempt. Existing modes
without a value use 1.25 seconds. Round 1 and spawns within each round
keep their 1.25-second interval.

Enable **Alternating waves** on the Zombie Horde page to use the
[survival rules](ENGINE.md#zombie-horde-progression). Set the opening
count, speed and HP. Turning this option off restores the linear settings.

To sell an interactive door, select its closed leaf and choose **Advanced >
Object settings > Components > Identity / interaction > Horde door price**.
Enter a positive whole number of points. Zero removes the price. The price
locks the door on load. Set the interaction's world label to name the
destination in the purchase prompt. Disabling Horde removes door prices
and reward assignments.

Use distinct prices in route order and put the most expensive shortcut last.
Each leaf must straddle a shared room boundary. Use separate, non-overlapping
room footprints and give the starting room at least one window with a linked
spawn. Quick Test and export check the inside landings against this sequence.
An unlocked room adds spawn options to the current wave without adding zombies.

### Zombie Horde windows and spawns

Open **Tools > Project / export > Game Modes > Zombie Horde** to enable the mode.
Turn on **Enable health for this map** under **Game Modes > Health** to play.
Select the entry wall in the viewport and open **Windows** on the Horde page.
Use **Add empty window** if needed, then designate the face on the outdoor
side. **Fit 1 board**, **Fit 2 boards**, and **Fit 3 boards** space boards
across the inside face and show their positions as amber guides. **Clear
boards** opens the aperture again. Each change is one Undo step.
All fitted boards must be within striking distance. A zombie knocks them
down one at a time, starting at the sill. An empty window needs no strikes.

Use **Place exterior spawn** and hover over a visible walkable floor on
that side. The viewport shows a purple marker with an arrow to the window.
Click to place and link the spawn at that exact floor position in one Undo
step, or press Escape to cancel the preview.

The **Spawns** page also lists each spawn's feet and linked window. Use **Link
or move** to change the target. **Link** keeps the current position if the spawn
is outside the chosen window. **Move** lets you pick another position. Removing
a window designation clears its boards and marks its spawns unassigned. Quick Test and
Final Build require each spawn to have a safe exterior approach and a clear
clamber with a supported inside landing.

To repair a barricade in Quick Test or in game, pick up a loose board with
**Interact** (default **E**). From inside, aim at its original slot. Press
**Interact** again when the green outline appears. A blocked attempt leaves
the board in your hands. Aim away from the slot to drop it, or left-click to
throw it.

### Materials and structural details

The material picker shows **24 small tiles in four rows** by default.
Medium tiles show 15 in three rows. Each 160 × 120 preview includes
the material tint. Focus a tile to read its full name and ID.

To choose a [worn finish](ENGINE.md#worn-surface-materials), select a
surface and search Materials for `damaged`. Filter by theme or search
for a finish such as `Chipped`. Choose the tile and use **Apply**.
Save the project to keep that selection when you reopen it. Other
surfaces keep their existing finishes. For dry olive carpet, search
for **Clean Olive Carpet**.

The desktop layout anchors panels to the actual window edges, uses spare space
for the viewport and derives control density from logical window size. Pointer
conversion uses the drawable separately, including doubled-density Retina math.

More geometry and props remain in contextual sheets. Detailed controls follow the selection. Ramp Offset is
relative to the carrier room floor; Rise is signed toward the footprint's longer
axis, shown by UP +/-X/Z. Width/Depth choose the run axis (ties select X). Turn
uses quarter turns and preserves the two endpoint heights; square quarter turns
are refused because the format cannot express their changed axis. Recess Offset
is signed; negative lowers the basin and positive raises a platform. A region
has no independent thickness. Even narrow height changes retain their
authored edges. Water remains an independent preserved collection.

**Build > Arches > Curved wall** opens the numeric centre, radius, thickness,
angle, finish and trim controls. Use the selected curve's inspector to edit it.
On a curved wall, the segment count controls the straight faces you see.
Picking and collision follow the faces with short axis-aligned boxes.
Trim follows the inner and outer edges, including the join on a full ring.
Bottom trim needs a continuous floor and enough height under the lowest
part of the wall. Ceiling trim needs a flat roof. Two bands must fit
without overlap on the wall itself, even beside a taller room.

A flight needs some room support. Its centre may extend over a void.
The unsupported portion provides no walking surface. Where ordinary
stairs overlap other stairs, or ramps overlap other ramps, the later
entry covers the earlier one. Treads supply their own walking surface.
For a pool entry, cut the global floor regions into rectangles that meet
the stair or ramp edges. Overlapping a global region with a flight or ramp
fails validation. Water can cover both the treads and adjacent basin bed.
Picking a tread selects its supporting room.

Select a room, then **Room shape** to choose a snapped world-space rectangular
opening or add an upper floor. A cut replaces the selected room with up to four
strips and removes **both its floor and its ceiling** inside the rectangle.
It preserves materials, tile frames and unknown record data in each strip.
Other storeys remain; a through shaft requires explicit cuts on each storey.
The upper-floor tool copies the footprint one room height above, retaining the
lower ceiling. Gable splits, occupied upper space, and ambiguous global walking
modifiers are refused. Connect storeys through a separate shaft/landings; ramps
and regions affect every overlapping room footprint and ramps cannot span
different room floor planes. These operations are one undo step each.

### Safety check

**Tools → Safety check** runs a bounded background review of the current
revision in either workspace. Findings
separate void/drop and player-collision risks, geometry overlap, duplicate or
coplanar sheets, and material/depth uncertainty. The editor reuses the production
prepared-geometry checker, samples room/ramp edges at the player's crouched jump
apex, checks deep-basin exits, and compares actual transformed static GLB
triangles with architecture and other models. Colored bounds localize risks;
measured triangle pairs are outlined when available. `View in viewport` closes
the details; reopening Safety retains the reviewed finding. Model collision
warnings and envelope layering estimates are labeled estimates, not triangle
proofs. Intentional artistic intersections remain unchanged; decals use their
separate depth-biased pass and are excluded from model coplanarity comparisons.

Safety bounds its interactive work before and after geometry preparation.
The floor estimate allows up to 32 million cells including the perimeter
margin. A separate estimate allows up to 256 million cell and collider pairs.
It counts every slice of a curved wall or vault against every cell, even
though the flood starts inside each room and tests barriers at its frontier.
The model review stores up to 200,000 transformed triangles and allows
16 million spatial tree and triangle pair checks. Large floor faces can
span many branches, even when only the feet of a model touch the floor.
**Review limits** reports incomplete coverage when a limit is reached.
These limits do not alter collision resolution or export validation.

The review shares
the offline wall-plane/thickness classification, rectangular endpoint checks,
emitted opaque wall UV measurements and room-surface comparisons. Short gaps and
tails within 5 cm can offer **Weld / trim this endpoint** when one solid carrier
covers the full wall thickness. Existing overlapping L/T contacts are valid.
Near corners/footprint cracks up to 35 cm remain review-only beyond the weld
tolerance. Partial-thickness corners, competing carriers, intentional angles, openings and
different heights require review. Existing collinear union and covered-face
clipping remain authoritative; no arbitrary intersection is cut or flattened.

The review also samples player width/standing/crouch headroom at openings,
stairs, ramps and spawn, checks endpoint landings, and reports small room/floor/
ceiling seams. Solid carriers are clipped out of floor-gap findings through the
existing covered-face helper, including real opening slices. The loader retains slope/riser and closed-door validity gates;
Safety adds the authored door pose and local route evidence. Floor and wall
texture scale comes from the shared material table. Ceiling tile-frame and
measured square-corner phase breaks are review-only: a different orientation
can be intentional or invisible on symmetric artwork, and walls have no local
wrapping-frame correction. Generated trim retains its continuous run mapping.

**Preview fix** renders a private candidate; Close, Esc or **Back to finding**
restores the source view. Available corrections include exact simple duplicate
removal, identical-setting rectangular wall union, supported plane alignment,
structural ceiling clearance, small measured floor-prop mounting gaps and
restoration of a catalog prop's supported collision. Mounting and collision use
the existing tools; floating/embedded scenery, physics, fitted spans, arbitrary
wall mounts and ambiguous attachments are not inferred or moved.

Use **Choose for group** on each desired correction, then **Preview group**.
Conflicting edits or changed shared carriers refuse the whole group. **Apply
preview** commits compatible choices in one undo step and starts reanalysis.
Locked or hidden objects, protected placement intent and every intervening
source change block acceptance. Lock changes invalidate the cached review, so
unlocking can immediately run a fresh scan. Deletions address original records,
so array shifts cannot redirect another correction. Individual preview remains available.
**Cancel analysis** (or closing the review) cooperatively stops background work;
cancelled partial results never become findings or fixes. Full scans remain
deterministic and bounded; only the first 16 eligible plane-alignment proposals
receive planner post-checks per scan. No resumable/dirty-region cache is used.

The checks are not an exhaustive no-clip, watertightness, reachability or rendered
z-fighting proof. Edge sampling can miss narrow routes; motion, alpha pixels,
water, ladders and every camera/depth situation are not simulated. Oversized
scenes, missing models and exhausted budgets produce explicit incomplete-review
findings. Play-test jumps, shafts and pools.

The current geometry revision is **17**. The [compiler fingerprint](MAP_COMPILER.md#what-a-build-does)
also tracks preparation code. Build the level again or export its complete
project to include corrected mesh, props, collision and navigation together.

`Ignore for this placement` dismisses only the selected warning and its measured
instance/geometry context. Save persists it; normal finding navigation skips
saved decisions. `Review saved` shows active and stale decisions, with
`Clear ignore` restoring normal review and correction eligibility. These edits
support Undo. Other warnings on the same item and other placements remain
independent. A meaningful placement or affected-geometry edit reactivates the
warning. Props with unknown dimensions and unsupported geometry use
conservative contexts, which may reactivate a decision more broadly.

Every correction gateway, including the shared batch helper, skips ignored
issues and protects their placements/support context. An unrelated correction
that would affect protected context is refused for explicit review. Clearing a
decision is a separate authoring action; source validity checks always remain
active. Metadata details are in [the project and package contracts](ARCHITECTURE.md#data-that-crosses-the-boundaries).

### Wall signs

Choose **Tools → Props / sounds / signs → Add Wall Sign**. Point at a
rectangular wall's broad face to preview the sign and click to place it.
Escape or loss of focus cancels the uncommitted preview. The sign sheet
opens after placement. Select a vertical decal to edit it again.
Choose the printed artwork (HOME, POOL, OFFICE, COSMIC LANES, LANTERN HOLLOW,
WINTER, BEACH, FRUTIGER AERO, CENTRAL HUB or PLACES). Lettering and the subtitle
belong to those committed images; the current decal format has no free-text field.

Smaller/Larger and the Width/Height inspector preserve the hub sheets' 4:1
ratio. **Exact transform** accepts both dimensions together. Position is
the world-space centre, and Spin is rotation in the wall plane. Facing chooses
the next cardinal wall normal and mounts to the nearest compatible wall as
one undo step. Mount to wall repeats alignment without adding another offset;
snapping affects tangent coordinates only. The whole rotated rectangular
footprint must fit solid wall coverage, including a continuous lintel across
opening slices. Automatic sign mounting needs a straight cardinal wall face.
Use the numeric transform for deliberate positioning.

Wall signs use ordinary scene selection, move axes, lock/hide/isolate,
duplicate/delete, Undo/Redo and Save. Duplicate finds a disjoint supported
area on the existing wall plane, and safely refuses when none fits. Repeated Add clicks
cannot stack overlapping signs on the same wall plane. Moving a wall retains the existing attached-decal behavior, and
a locked sign prevents that carrier edit. The existing depth-biased decal
renderer, lighting, package dependencies and source recovery are shared by
editor, export and Play; no generated text texture or new sign prop is added.

### Fixtures, sounds and gameplay objects

Open **Tools → Props / sounds / signs** for built-in fixtures, sound emitters,
entities, doors, triggers, fog and spawn points. Choose an installed model
or sound when prompted. Objects share the scene list, viewport selection,
numeric transforms and Undo history. **Object settings** opens the selected
object's controls. The model row of a prop opens the built-in library.
Choose a tile and select **Replace** to update the selected prop.

Lights expose fixture family, illumination power/range/colour, separate visible
face emission, enabled state and runtime switching. Use **Fixture details**
for a full record. **Wall > ceiling** or **Ceiling > wall** starts a mount
change for review. Choose a compatible housing and inspect the preview
before applying. With Snap enabled, newly placed fixtures and props
mount against their real carrier using the fixture back or transformed model
bounds, with 2 mm separation outside the geometry checker's coplanarity tolerance.
`Mount surface` repeats this explicitly; manual position and rotation
remain available. Prop Y stays floor-relative and permits negative offsets;
yaw, pitch and roll preserve deliberate embedded or sideways scenery through
save/build/play. Snapping never continuously pulls an edited placement back out
of an intentional intersection.

Place the **Home Extractor Hood** above the **Home Enamel Cooker** using X,
Y local, Z and Yaw. Set **Chimney** in Properties to the distance from the hood
underside to the ceiling at Scale 1. At other scales, divide that distance by
Scale. The chimney adjustment leaves the canopy and duct width unchanged.

Sound emitters have no runtime model. Use **Listen** to preview a cue quietly
for up to three seconds. Set gain, looping, play-on-load, enabled state and
the **World** or **Real** clock. **Positional** uses the emitter's world
position. Turn it off for level-wide ambience. Adjust near and far distances
for a custom range or choose **Use cue range** to restore the installed
profile when available. With play-on-load off, an event can start the emitter
and use its loop policy.

Under Assets → Props, choose **Physics** to open the Physics Prop placement form.
**Lock Object Physics** starts off and **Allow Physics Block Pickup** starts on
for eligible models. Locking keeps the body fixed and non-pickup in play while
saving the independent pickup choice. **Only NPCs can move this prop** starts
off and requires unlocked physics. It keeps the loose prop solid and fixed
against gravity and impacts, and overrides the saved player pickup setting.
An NPC can carry it and leave it fixed at the release pose. Resetting its physics
group restores the authored pose. Change this option on an existing dynamic prop
in its Gameplay properties. Use **Place** for ordinary prop placement.

A prop's `Physics` toggle opts only that placement into the shared rigid-body
system. Pickup, mass and solidity remain contextual controls. Movable items load
frozen and wake when interacted with or activated by a trigger; enabling physics
assigns a reusable activation group when needed. Entity `Behavior >` configures
the existing shared idle/wander/follow/flee components and navigation agent.
Use **Test Map** to check paths and collisions. Check the compiled navigation
in the standalone player after building.

In play, [movable props](ENGINE.md#movable-prop-lighting) cast lightweight
projected shadows both in motion and at rest. Fixed scenery keeps world
lighting. The placement's occlusion setting still controls shadow casting.

Doors use hinge coordinates, width/height/thickness and closed-leaf yaw. Place a
leaf in an existing wall opening; creation defaults closed with an E interaction
binding. The capability sheet exposes two-way opening, locked state, swing angle
and speed. Two-way opening chooses the side away from the interacting actor;
targeted trigger actions use the same shared door dispatcher.

Triggers are resizable axis-aligned boxes. Their translucent guides are visible
only in the editor. Choose **Player**, **Carryable prop**, **NPC**, any player
or item, any physical item, a held/unheld item, an exact item or an entity.
Use per-actor occupancy for independent visits or aggregate occupancy for
first entry and final exit. **Events / actions** sets entry, exit or dwell,
one-shot policy and cooldown. **Dwell seconds** defaults to one second.
A repeating dwell rearms when the occupant leaves. Ordered actions can
play an emitter, open a door, spawn at a point or activate a physics group.
The shared runtime validates references and enforces action and occupancy limits.
Configure policy before adding actions if preferred; an empty trigger keeps a
validated editor draft and produces no runtime action until an action is added.

### Spawn templates and encounters

Open **Tools → Spawn templates / groups / encounter** to manage templates, points, groups
and the encounter as a single draft. Add a template and choose its installed
model. **Replace components** can copy from a placed actor. Add a point,
choose its template and optionally assign a group. Choose **Apply all** to
commit the draft. Select a point to edit individual capabilities of its
shared template. Changes to that template affect every point that uses it.

Entity spawn points are visible movable markers, separate from live placements.
Choose a built-in prop or character, set **Model scale** and **Lifetime s**
(zero keeps the spawn alive until removal or reset), or select an existing
template. Set scale before choosing a behavior because the navigation body
uses the current model dimensions and scale. **Scripted character / animation**
adds an idle AI body and an animation component for Luau `navigate` and
`animate`. It uses the installed mannequin and Feltling walk clips or the
Tall Guest run clip. Reapplying the preset updates a clip-only animation
to the model's idle pose and preserves animations with playback settings.
A trigger's spawn action names the point. The shared entity runtime creates
and expires the instance. For a player's own spawn, use [Player Start](#spawn-and-test-here).

Regional fog fills a bounding box; ground fog independently fades upward from
its authored base. Transform sets their footprint and height. Configure sets
extinction density, colour and horizontal edge softness. **Authored lighting**
shows the atmosphere in the editor cutaway. **Neutral inspection** isolates
the geometry. Open the built map in the player to see the full ceiling.
Fog and trigger guides stay in the editor.

Explicit mounting supports flat ceilings, axis-aligned solid wall faces and
continuous floors/ramps. A gabled/open ceiling, incompatible fixture family or
footprint crossing a step is refused without moving the object. Fixtures retain
their existing yaw-only mounting contract. Fitted spans/floating props retain
their own upright poses; tilted finite-area attached lights retain horizontal
emitter footprints. Manual transforms and intentional solid intersections remain
available. Runtime visibility uses transformed prop triangles. Collision
can use conservative transformed envelopes.

### Actor lifetimes and encounter scopes

Select a placed character and open **Object settings**. In Basic, clear
**Start active** to keep the placement visible for editing and absent in
play until activated. This control applies to non-solid characters without
fixed lighting, item physics, carry or obstacle components, or a dedicated
mechanism or creature controller. Actor glow and ordinary AI are supported.

In **Events and actions**, use the advanced actions below. For ID lists,
enter 1 to 64 distinct owner IDs separated by `|`.

- **Activate or deactivate actors** sets the requested membership. Turning
  an actor off releases its live state. Turning it back on starts it at its
  authored pose. To rewind an already active actor, use reset.
- **Control spawned actor route** targets a runtime name or the live member
  of a spawn group. Select an entity spawn point and use **Actor route /
  ordered steps** to author a path without placing a character. Spawning
  there starts it automatically. **Assign** starts a selected route from
  the instance's spawn pose. **Stop** pauses, **Start** resumes and
  **Restart** rewinds. Use a template without AI for route movement.
  Steps use world coordinates. Check clearance from every intended start.
- **Reset selected owners** rewinds placed actors to **Start active**,
  removes named live spawns and restores the selected timers, interactions,
  triggers and object state. Include the event owner to rearm a once-only
  action and the sequence owner to cancel an active run. Start the next run
  explicitly. Leave persistent controls out of the list.

## Logic and linked exits

Open **Tools > Environment / space** in any map. **Logic nodes** creates
named nodes. **Wiring / linked exits** edits individual event bindings. Use
**New** for each connection, choose a source, event, action and target, then
**Apply**. Type a value or use **>** to cycle valid choices. Set **One shot**
for a connection that should run only once. Use the existing event inspector
for bindings with several actions or conditions.

| Node | How to drive it |
| --- | --- |
| All | Set A with `on` and `off`. Set B with `b_on` and `b_off`. Both must be high. |
| Any | Use the same inputs. Either high input enables the output. |
| Delay | `on` starts the interval. `off` cancels it or clears the elapsed output. |
| Counter | Each `on` counts toward the threshold. The output stays high until reset. |
| Latch | `on` sets a named flag. Send `reset` to clear it. |
| Reset | Each `on` sends a pulse. Connect its `on` output to another node's `reset` input. |

Use a node's `on` and `off` events to drive another node or switch a door
or light. **Test Map** displays node inputs, timer progress, counts and
connection states. **F2** toggles the display. **Page Up** and **Page Down**
move through the wiring. A spent one-shot stays spent for the rest of the
playtest. Resetting a node does not rearm a one-shot connection.

For an exit, open **Arrival markers** in the receiving level. Save a marker
with a unique name, floor X/Z and facing. Add a latch in each map
for each flag you want to keep, using the same ID on both sides. On the
departure map wire `enter_volume` to `exit`, select the target level and
marker, and list the latch IDs on the next page, separated by commas. A blank
list transfers nothing. Wiring resolves destination markers and flags against
the other member. Fix referring exits before removing a required marker or
latch. **Check project** and export check the saved links between members.
Use [Export complete project](MAP_COMPILER.md#project-builds-and-exports)
and test travel in the native player.

## Laboratory kit

Search for `laboratory:` in Assets. The workbench top is 0.90 m above its
base. Place the glassware just over the top. Each piece has a pickup body
and uses the [engine's glass physics](ENGINE.md#laboratory-assets). Wall signs
include arrows, chamber numbers, inspection labels and two hazard pictograms.
Use `laboratory:cassette` as a ceiling light to get the housing and diffuser.

- Fit the observation frame to a 3.20 × 1.50 m solid **Horizontally Ribbed
  Glass** opening. Centre it through the wall, with the frame base 0.08 m
  below the sill. A 1 m sill leaves room for the 0.76 m control desk.
- Fit the motorized door to a 1.80 × 2.24 m opening. Its leaf slides 1.802 m
  toward local +X. Leave a pocket beyond the jamb. Two parallel wall faces
  with a clear 0.20 m gap centred on the door allow the leaf to travel.
- Place a load plate and an 8 kg calibration weight (`laboratory:weighted_cube`).
  Wire `enter_volume` to `open` on the door and `light_on` on each optional
  signal strip. Pair `exit_volume` with `close` and `light_off`. The plate
  already animates its own press and release. Check the orange idle and blue
  powered lenses in Test Map and the player.
- A 1.50 × 2 m grate on 0.60 m supports puts the walking surface at 0.72 m,
  level with the four-step stair. Fit 2 m rails along the sides. Cable runs
  use 2 m straight trays, bends, tees and 1 m drops.

In **Test Map**, put the weight on the plate and walk through the doorway.
Remove the weight and check that the door closes and the signal returns to
idle. Keep the plate, doorway and approach visible from the same position
while adjusting the timing.

## Luau source workflow

Open **Tools → Scripts / Luau**. The module list shows scope and pending edits.
Choose an existing module, a blank module or an [event template](#event-templates-and-behavior-blocks).
Inside source text, Enter and Tab edit the buffer. **Check** uses the live
sources. Open **Diagnostics** and use **Open at error** when the checker
identifies a module. The control includes a line number when available.
Changing the buffer invalidates the prior result. Each **Test Map** starts
with fresh script state and includes pending edits.

Use the scope controls to link or detach a module. **Scene** writes an
undoable link in the level. **Member** loads a module for that member from
the manifest. **Project** loads it for every member. Saving a manifest scope
publishes pending sources after checking affected members. A shared source
edit affects every linked map. Detaching keeps the file. Remove dependent
actions or controllers before detaching their module.

To use a script from an event, choose the owner and event, open a linked
module, then choose **Link handler** and its exported handler. Verify the
owner in the picker. Configure once, cooldown, trigger filters, actions and
conditions on the event. Complete export includes declared modules.

### Scripted encounters

Use one ID or an array for `api.set_active` and `api.reset_scope`. Reads
observe the world at callback entry. Commands run in order after the
callback succeeds. Keep the encounter clock local to its module and reset
it explicitly in the handler that rewinds the encounter.

```luau
local elapsed = 0
return {
    toggle = function(api, event)
        local enabled = not api.active("guard")
        api.set_active({"guard", "lookout"}, enabled)
        api.prompt(event.subject, if enabled then "Stand down" else "Call guards")
    end,
    rewind = function(api)
        elapsed = 0
        api.reset_scope({"guard", "lookout", "alarm_timer", "gate"})
    end,
    send_patrol = function(api)
        api.spawn("west_entry", "scout")
        api.route("scout", "assign", "patrol_path")
    end,
}
```

Use a route owner ID for the path. For a live named spawn, call
`api.route("scout", "stop")`, then `"start"` to resume or `"restart"` to
begin again. Each instance has its own progress. `api.despawn(id)` removes
a runtime spawn or deactivates an eligible placement. `api.toggle_label(id)`
changes the interaction label. `api.reset()` still reloads the whole level,
including script locals.

## Complete projects and source recovery

### Choosing a member and its menu caption

Choose **Project/Export → Levels** or find **Switch level** in Tools.
The [level picker](../src/editor/projects/members.rs) filters by menu title
or stable level ID. Page through the results and select the intended ID.
**Open** marks the member being edited, **Entry** marks the starting level
and `*` marks unsaved level edits. Switching keeps each member's pending
edits and Undo history. The toolbar's **Unsaved changes** also covers
pending scripts and unpublished package edits.

**Use selected as entry** changes the starting level. **Explore menu** can
show **All maps** or **Entry only**. Internal destinations remain available
for travel in either case. **Selected map title** and **Selected map
description** edit that member's menu caption. A blank title uses its ID.
These captions are separate from the project **Name**, **Author** and
**Description**. None of them rename a level ID or source path.

**Package version** starts at `1.0.0` and uses `major.minor.patch`. Increase
it when distributing changed content. The compiler stamps the target Places
version separately. Project metadata, menu images and membership publish
with pending edits in the same save operation. In an opened package they
remain in the working project until you update the archive.

**Level menu image** offers **Choose PNG**, **Paste path**, preview and
**Remove**. Use a static 16:9 RGB or RGBA 8-bit PNG up to 1280×720 and 4 MiB.
The project stores the original bytes at `thumbnails/<sha256>.png`.
Only the entry level can inherit a package image. Removing its image also
clears that fallback while keeping shared PNGs intact. Check the chosen
level's **Explore** card after importing an export. See the
[image and packaging checks](INSTALLATION.md#0150-hosted-packaging).
World textures, models and sounds come from the installed catalog.

### Linking levels

**Allowed transitions** takes comma-separated destination IDs from this
project. Adding a **Change project level** action declares its destination.
The transition list uses the level's ordinary history. Scripts can call
`api.change_level(id)` for a declared destination. The first navigation
request in a frame wins and `api.reset()` cancels pending travel. A basic
transition starts the destination at its authored spawn with fresh world
and script state. Use [linked exits](#logic-and-linked-exits) to choose an
arrival and carry specific flags.

### Exporting, updating and recovering

**Export complete project** saves the project, builds every member and
includes the editable manifest, levels, scripts, mode copies and thumbnails
in one `.placesmap`. Choose a path in an existing writable folder. A linked
map needs its siblings, so use the complete export to test travel in Places.
**Build Map** produces a single playable member without the editable source
set. Use its original project or JSON to continue authoring.

The [publication guard](MAP_COMPILER.md#publication-and-cancellation) checks
an existing destination's identity. A single build requires matching map and
package IDs. A complete export can replace only a complete archive of the
same project. The destination must remain unchanged during compilation.
Choose a fresh name to keep another output. After a refusal, reopen the
export field to correct the path.

- **Open Map → JSON map or .placesmap** opens an editable complete package in
  a temporary project. Opening alone leaves the original unchanged. **Save
  Map** or **Update** rebuilds every member and requests replacement at the
  original path. The guard checks the last opened or successfully updated
  package index. If another writer changed the package, resolve the conflict
  before trying again. After a cancelled or failed update, keep the working
  project open while deciding what to do with unpublished edits.
- **Recover editable project** validates a complete package and writes the
  exact embedded sources to a **new** project folder. Choose this option
  for a permanent editable copy. It is available from **Project / Recover**
  in an empty editor and **Project/Export** in an open project. An existing
  destination is refused. The editor opens the folder after publication.
- **Explore → Import file** in Places installs playable content. It cannot
  reconstruct editable sources from an ordinary single-member package.

## Navigation inspection

Open **Tools → Navigation inspection**, then **Prepare navigation**.
The production navigation compiler checks the current document snapshot in
the background. **Cancel navigation** requests a stop. Neither operation
saves a source, changes lighting or writes a package. A source change, Undo
or level switch hides stale coverage and routes. Prepare again when the
panel reports **STALE**.

Cycle through prepared bodies or authored actors. The panel shows radius,
height, step limit and door capability. Coverage colors connected regions and marks
clearance/door refusals red. Use the height slice to inspect overlapping floors,
or show all floors. The displayed cell count makes the 12,000-cell overlay cap
visible. The underlying query still uses the complete navigation graph.

**Start at agent** uses the selected actor or spawn point's authored position.
Use **Pick start** and **Pick goal** to select floor cells in the viewport.
Press Esc to cancel a pending pick. **Clear route** removes the route and
its markers. Choose **Build** in the panel to return to the build tools.
Feedback distinguishes invalid endpoints, disconnected/unreachable routes,
complete routes and budget-limited partial routes. It also reports expansions.
The inspection uses authored door state. Moving props and actor avoidance must
be verified in Play, where current physics and actor bodies are available.

## Object settings and capabilities

Use **Tools → Find scene object** to search by name or identity. Clear the
query to restore the full list. Select an object, then open **Object settings**
or the relevant inspector action. **Capabilities** groups identity, interaction,
typed state, events, light circuits, physics, AI, beam response and attached
audio according to the selected owner. **Manage components** adds or removes
supported components. An installed choice picker shows valid assets or clips
for the current model. Use its filter to narrow a long list.

Instance and state renames update structured references. A map with Luau
modules can require a manual review of scripted names before the editor
can accept a rename. **Tools → Events and actions** edits a specific owner
and binding. Select a condition, action, sequence or step before editing,
moving, copying or removing it. Review the order before applying. An exit
binding is separate from an enter binding. For triggers, choose the allowed
actor or item, held policy when applicable and the receipt rule for physical
items. Receipt can use overlap, centre or settled centre.

**Project/Export → Map settings** includes presentation, fog, **Start pose**
and **Finishes**. Set default floor, wall and ceiling materials and shine for
surfaces that inherit them. A surface override stays independent until reset.
**Map crosshair** is an undoable map default. In Places, `/crosshair help`
explains player overrides.

### Physics and placement

Select an editable prop and open **Physics & placement**. Choose **Body**
for scenery, fixed, dynamic or kinematic behavior. Use **Contacts** for
contact dimensions and related settings. **Shape** supports fitted profiles
and explicit boxes, spheres, cylinders, convex hulls and compounds.
**Compound parts** edits individual primitives, while a hull needs at least
four non-coplanar points. If fitting needs a resident model, make the prop
visible, let the scene finish loading and reopen the sheet.

Inspect **Water**, **Model**, **Materials**, **Lights** and **Light details**
for the selected placement. **Mechanism** appears for supported models.
The sheet explains conflicts when a controller already owns motion or when
an attachment requires a fixed body. Use **Check draft**, then **Apply
changes** to commit the validated settings. **Cancel** discards the draft.
The simpler **Use fitted catalog fixed shape** action uses the installed
profile where available.

Entity Configure includes **Shadow only**, independent of **Solid** and AI.
It retains the posed model solely for real handheld-flashlight shadow casting;
Play hides the colour/reflection/emission mesh. **Neutral inspection** keeps
the authoring mesh selectable. **Authored lighting** applies the runtime
policy. A spawn point applies the flag to its shared template.
Undo/save/reopen retain it. Use a supported animated model; unsupported or
character-budget-exceeded placements fail closed with a diagnostic. See the
[map and package contract](ARCHITECTURE.md#data-that-crosses-the-boundaries).


## Structure and environment tools

**Tools → Environment / space** groups room, structure, effects and behavior
forms. You can also search Tools for a specific task. Select a room before
changing its ceiling or making an owned floor section. Use the record arrows
to edit another record or **New** to start one. Field pages stay within a
record. Optional values can inherit defaults. Use **Reset** where offered.
Vector components require numbers. **Preview** validates the candidate,
**Apply** enters one Undo step and **Cancel** restores the scene. Unchanged
and unknown source fields remain intact.

Start a ramp with **Add Ramp**, then enter its destination and dimensions.
Staircases use the longer footprint axis as the run. Landings are ordinary
room sections. Rails have an explicit world base Y and optional rise, or
follow the floor when omitted. For stairs, ramps and ladders, inspect the
preview guides, entry and exit heights, landing contact and sampled clearance.
A missing landing may be intentional while the next floor is being built.
Check both ends again after adding it. Resolve a blocked centre line or low
headroom before relying on the route. Walk it in **Test Map**.

A selected-floor override splits only that room into owned rectangular sections,
keeps its ceiling plane and adds short boundary faces for an elevation change.
Other storeys retain their materials/elevations. Existing overlapping global
regions/patches, slopes and ambiguous same-plane carriers are refused explicitly;
use the GLOBAL forms to remove/rework those records first. Their warning explicitly
identifies the effect on every overlapping storey. Water preview includes X/Z elevation
slices with real room/ramp/stair samples and the selected water depth band.

### Room and water audio

Select a room, then open **Room ceiling / acoustics** in the space and
environment tools. Activate **Room ambience** to switch from **Automatic**
to `quiet_air`. **Music** independently switches between **Off** and
`pool_spa_01`. Give adjoining rooms the same music for continuous playback.
Set only the ambience for a quiet unscored room. Reflections start at 0.18
with a decay multiplier of 1. The **Acoustic material** form overrides
absorption by band and solid transmission for a material ID.

In **Water volume**, open the last page and activate **Water sounds** to
switch between **Default** and `quiet_pool`. Select each adjoining part of
a pool, including its shallow shelf. This changes lapping, wading and
swim contacts. The surface material, opacity and current remain independent.
An existing circle can keep blank width and depth.

Use **Preview** to validate, then **Apply** for one undoable change. Returning
a choice to its default omits the optional field. Saving checks the selected
recordings. Reopen the level or use **Test Map** to check the choices.
These [installed selections](MAP_COMPILER.md#installed-audio) are separate
from the sound emitter list and need no play-on-load or trigger action.

### Routes and item contacts

Route forms preserve ordered existing steps and offer Move, Wait and Pose
steps. Field labels identify step numbers. The editor displays a sampled
path preview. Validation retains the finer
collision/support check. Walking support follows the actor's current storey and
cannot silently fall to another floor. Navigation AI remains its separate system.

Safety includes exact dormant-item shape penetration candidates. Resting contact
within 2 mm is excluded; artistic placements receive no automatic movement.
Play's developer `/trigger show` also displays the nearest authored item's
actual shape centre and held/dormant/awake/sleeping state, plus nearby receiver
bands. Green means eligible occupancy under the real receipt/filter policy;
script conditions and completion remain separate. Ordinary gameplay warns after
a blocked release or sustained held-motion refusal. The overlay is opt-in.

## Basic and Advanced authoring

The editor starts in **Basic**. The mode button or Cmd/Ctrl Shift M switches
to Advanced and back. Both modes share the document, selection, source
buffers and Undo history. Mode changes add no edits. **Basic** puts common
construction and finish choices beside the scene. **Advanced** exposes
additional pose fields and specialized controls. Use **Tools** in either
mode to find a task by title or command name. Cmd/Ctrl A clears the search.
Page Up and Page Down browse matches. Disabled commands explain what to
select or finish first.

Select a scene row to reach a floor or object hidden by another storey.
Labels such as Room1 identify footprints. A floor is a vertical storey.
Display labels leave stable object and level references intact. Choose
**Exact transform** to enter several related changes, then preview and
apply them together. A wall's **Endpoints / angle** control edits its run.
**Cancel** restores the previous view.

### Move or resize a room

Drag the selected prop, light or isolated room's colored viewport axis. Toolbar
snapping applies, Escape/focus loss cancels, release commits one undo step, and
numeric controls remain. Isolated-room dragging carries supported contained
records, explicit spawn heights and elevators owned by that room or its sole
landing hall. Local landing heights and incoming same-map links follow together;
destination identities remain stable. Shared elevator shafts, shared/stacked room
boundaries and coordinate-bearing global terrain/scripts
receive a refusal requiring explicit numeric/group review. It does not guess
which neighboring authored room should move.

To resize from the room's minimum corner, set **Width** or **Depth** in the
inspector or exact transform. Width moves the east edge and depth moves the
south edge. To move a different edge, drag its gold handle or choose **Room
shape** and enter the West, East, North or South displacement in metres.
The opposite edge stays fixed. Release commits one Undo step. Escape or loss
of focus cancels the drag.

Room height and ceiling edits preserve independent wall heights and adjust
supported full-height perimeter walls to the room's ceiling profile.
Perimeter wall slabs and their doors, wall fixtures and surface decals move in
one transaction. Side-wall openings keep their world positions. A resize
leaves ordinary contents in place. Move objects that would lose support,
split a spanning wall or resize an outside edge if a shared boundary prevents
the requested edit. Use **Connect floors with stairs** to preview a shaft
cut and landings before applying them.

## Event templates and behavior blocks

`Scripts > Event templates` offers start, interaction and volume entry/exit
handlers. Choose an NPC, item, target or room location and the options required
by the action, then Preview or Create. Supported actions include a message,
door/sound control, investigation, fetch/delivery, following, environment use,
and keyed AI cancellation/pause. Approach/contact coordinates are real world
positions: check the model, floor, reach and route in Play. Templates validate
references and shared-runtime limits; they cannot guarantee reachability.
Every creation writes a uniquely named editable module. It never overwrites an
existing source. `Blank module` starts custom code. Check reports the module and
Luau error location. Save, undo and source editing use the existing script editor.

The AI component form includes **Predator search delay s** (default 8) and
**Predator search radius m** (default 12). These tune baseline lost-sight
investigation and reachable outward search. Closed elevators block sight and
entry; fresh sight or noise can still redirect the actor. Authored routines
retain priority and are not silently replaced by the baseline search policy.

Select a placed NPC and choose `NPC behaviors`. `Enable AI` fits a navigation
body only for a new unconfigured actor; it does not replace an existing setup.
Drag or click blocks into an ordered routine. Drag sibling rows to reorder.
Actions include movement, wait, investigation/search, fetch/delivery, environment
interaction, follow/escort and patrol. Hearing rules accept Any or selected event
categories and a radius. Sight rules filter player, entities, instance IDs or
object types and expose range/FOV; shared line-of-sight checks always apply.
Perception responses can investigate, run an ordered routine, or send a bounded
alert. Receive alerts is explicit. Routines stop on failure; task priorities
select the active task. Explicit loops stay cancellable. All execution uses the
shared AI runtime, physical item reservations/contact and existing navigation,
perception, recursion and per-frame budgets. The form refuses malformed plans,
missing references, empty routines and over-budget values.

`Apply` retains visual ownership. `New Luau copy` transfers execution to a new
module generated from the same typed plan. Editing that module cannot silently
rewrite the visual plan. Ordinary Apply is refused while Luau owns execution;
`Use visual` is the explicit choice to unlink the generated module while keeping
its file and edits. An externally shared event-bound module is not silently
unlinked. Pending visual drafts survive closing the panel and mode switches;
a scene revision mismatch requires explicit Reload before applying. Save/close
pending form edits by applying them, or explicitly Reload to discard them.

Run the behavior in **Test Map** or **Play Here**, then press **Esc**.
**Inspect last test** shows the active and paused tasks, phase, step and
last result when you stopped. Run another test to refresh the snapshot.

Visual ownership metadata is stored beside the NPC as `editor_behavior` and
preserves the ordinary serialized AI component and Luau contracts.

## Light flicker

In either mode, select a ceiling or wall fixture and choose **Flicker / glow**.
Use **Apply fixture / circuit settings** to keep the lighting controller
or **Reload / discard pending fields** to discard its pending edits before
opening **Asset glow / Pulse**. Both tools use ordinary Undo, Redo and Save.

**Actual illumination** controls the selected fixture, or every fixture already
assigned to its shared circuit. Set a circuit in **Configure > Components > Light
controller > Shared circuit** first. A fixture on a circuit cannot be presented
as independently switchable: clear its circuit before choosing Individual.
The form enables Switchable for its members. All circuit members must share their
authored Casts light state. The form supports fixture-only circuits.

Brief dropouts, Stutter burst and Slow outage presets expose steady seconds,
dark seconds, burst count, gap seconds, start delay and Run on load. When on,
the light uses its existing **Configure > Power**; when off, it is zero. These
controls switch power between those two states. Shadows and the fixture
face follow the change. Indirect light settles as the renderer updates
nearby probes. Check the timing in **Test Map**.

**Asset glow / Pulse** opens the same record as **Tools → Animated emission**.
It changes visible emission across **all matching fixtures or material
surfaces in the level**. Choose an installed light or material, review the
effect, frequency, depth and phase, then preview and apply. For flicker,
depth 0.6 can lower the glow to 40% of its authored value. Removing that
record leaves the fixture's illumination controller alone.

**Actual illumination** creates a linked Luau module that controls the
game's lights through `api.light`. **Edit generated Luau / handlers** opens
its source.
The module exports `pause` (freeze phase/state), `resume` (unpause and unmute),
`mute` (hold off), `steady` (hold on), and `reset` (restore authored start settings).
Use the ordinary Scripts > Link handler picker to connect these to a prop, door
or trigger event without writing code. Run on load off starts paused; authored
Casts light off starts muted. Game pause stops simulation time, and a world reset
recreates the module. Execution has no wait loop and requests at most one light
state change per update. Direct unrelated `set_light` actions can be superseded
at the next flicker edge; use the module's mute/resume handlers for persistent
control.

Regeneration always writes a new source file. Ordinary Apply refuses to replace
a user-edited controller; **Replace link / keep source** explicitly transfers
ownership while preserving the old file and edit buffer. A module linked from
another event or the manifest cannot be silently unlinked: remove those links
before changing its generated preset, or edit its Luau directly. Disabling a
controller retains its settings/source and the existing Switchable/circuit flags.
Disable it before deleting a member, changing circuit membership/stable IDs or
changing Casts light; then reapply with the new arrangement. Editor metadata
`editor_flicker` records settings, members and source ownership without renaming
instance IDs or changing the package format. Blank/custom scripts remain available.


## Pillars and automatic trim

Open **Tools → Geometry / stairs** and choose **Rectangular
pillar** or **Circular pillar**. The first sheet edits useful dimensions and
position. Rectangles use a minimum X/Z corner; circles use their centre and one
radius. Blank base Y follows the floor and blank height follows the ceiling.
Use **Trim >** for the wall material, trim placement and trim settings. Click
placement to cycle **none / bottom / top / both**. Defaults are 9 cm high and
18 mm thick with the installed white baseboard material. In Basic mode, click
the trim material field to choose an installed baseboard by name and thumbnail.
The saved value remains its catalog ID; white is the default for new trim, and an
unavailable saved finish is shown as unavailable rather than replaced silently.

After Apply, **Pillar >** reopens the selected shape's sheet. **Material** opens
the existing visual catalog browser for its wall finish. Pose/drag, Copy,
Delete, Undo/Redo and Save use the ordinary document paths. Circular transforms
expose one diameter; rectangular footprint rotations use quarter turns.
Basic mode omits record-navigation/delete controls from the pillar sheet;
Advanced retains the existing detailed authoring controls.

Select a wall and choose **Automatic trim for wall selection** (also available
from Geometry). Bottom is the default. **Choose walls >** opens a paged
checklist; the settings show
the chosen wall numbers and accept direct number entry too. Preview leaves
source/history unchanged; Apply commits the whole wall set in one undo step.
Repeated Apply and later geometry changes regenerate the saved attachments,
including walls moved/stretched by the existing room-edge tool. New walls follow
the local ceiling by default. Manual baseboard runs remain in the same system.
When an attached band coincides with a saved manual run, the manual run keeps
visible-face ownership; coincident fronts and caps are drawn once.

Inspect a preview from several angles. Use **Authored lighting** before opening
the sheet when checking illumination, then check the compiled game as well.
Ceiling bands include their visible underside and omit the cap coplanar with a
flat ceiling. Pillar/curve bands follow the primitive's actual segmented polygon;
straight walls and trim lose buried fragments at their junctions. Texture distance
continues around the perimeter instead of restarting at every segment.

Floor bands require a continuous flat floor contact. Wall/curve ceiling bands
require a flat closed ceiling; shorter pillar capitals can use an explicit post
height. Steps, sloping/open roof fits, incomplete support and excessive miters
receive a named error before Apply. These tools preserve authored geometry and
do not straighten intentional distortion. Trim remains decorative; the existing
pillar/wall solids provide collision and occlusion.

The existing Frame command uses bounding-box distance and can place its camera
outside a nearby outer wall. Zoom/orbit inside before judging a close contact;
that general camera behavior is outside this trim phase.

## Review a wall-alignment plan

The native planner can review a saved level without editing it.

```sh
places --repair-geometry --level path/to/level.json --plan plan.json
```

Review the proposed wall, baseboard and floor edits. Apply them manually in the
native editor, validate and save there, then run the planner again.

## Construction generators

**Tools → Geometry / stairs** opens the same geometry menu in both modes.
Select a carrier wall for **Wall recess / niche** or
**Door/window surround**. Recess width/height describe the aperture; a fitted
5 mm liner on each side carries the side material. Depth cuts from the chosen
north/west or south/east face and must retain at least 5 cm of solid wall.
Thicken the wall explicitly for a deeper niche. **Make Doorway** remains a
through-cut; a recess never silently converts to one.
Its back material affects the cavity face; the opposite exterior keeps the wall
material.

Surrounds follow the saved opening dimensions. Frame width, projection, sill
projection and optional outer trim have separate controls/materials. The sill
is omitted at a floor-level doorway. Delete in the surround form removes its
surround, preserving the aperture. Frame and trim must fit the carrier edges.
Use the record arrows to choose an opening. The niche form's later page has
back/side materials and optional frame controls.

Select a straight wall, then use **Tools → Opening shape and dimensions**
to edit a cut. Choose **Window / bare opening** or **Window / glass** for
a window. Select the intended record before changing the installed glass,
pane shine, frosting or collision. **Remove pane** previews a bare opening.
Applying it clears glass, frosting, shine and the pane's blocker together
while keeping the aperture, sill and surround. Use the opening record's
delete action only when you intend to remove the cut.

When changing a wall, opening or room, keep the whole rectangular cut
inside the wall and under the roof across its width. The same fit check
runs while dragging a room edge and when changing the roof. Lower the sill, reduce
the size or raise the ceiling if the editor reports a missing or partial cut.

For a selected light, **Mount to surface** fits the niche backing.
Moving the carrier wall carries that fitted light with its other attachments.
After changing the niche depth or aperture, explicitly remount/review fittings;
there is no persistent niche-specific fixture anchor.

**Place railing path** collects a start and successive corners. **Apply path**
commits all sections/posts in one undo step; Escape discards the whole preview.
**Edit railing / fence** adjusts height, post spacing, materials and endpoints.
Automatic elevation splits at stair/ramp boundaries and follows their profiles;
corners share posts. Advanced world Y/rise overrides remain contextual. Paths
must retain floor support, fit the ceiling and avoid existing collision.
Corners use fitted miters; reversals and corners too tight for their sections
refuse. Use simple paths and inspect unusual crossings and flight transitions
in Play. This tool does not generate a structural support system below a fence.

**Connect crouch tunnel** takes two mouth centres on one room floor and snaps
the route to X or Z, displaying a private shell before the second click applies
it. **Edit passages** adjusts the selected room's saved passages. Default
clearance is 1.05 m, width 1.1 m and shell thickness 0.1 m. The actual player is
0.9 m crouched and 1.8 m standing; permitted clearance is 0.95–1.60 m. Both mouths
need 0.9 m standing landings. The room supplies the passage floor. Sources store
room-local endpoints, so moving the carrier carries the shell; invalid resizing
refuses. Deleting a carrier or generator removes its derived geometry.

For a walk-through hallway, open **Arches** in Build and choose **Full passage
with straight sides** or **Full passage from floor**. Click the two mouth
centres to set its length. The same arch runs the whole way between the
mouths, and the room supplies the floor. Both start 2.40 m wide with a 2.35 m
crown. Select the carrier room and use **Edit passages** to adjust the
endpoints, width, height, shell and material.

To build by measurement, open **Tools → Geometry / stairs → Edit
passages** on the carrier room. Choose **New** for another passage.
Enter the two mouth centres relative to the room, then cycle **Passage
shape** on the second page. **Rectangle** uses the crouch limits above.
For **arch** (straight sides) or **floor_arch** (curve starts at the
floor), set clear width to 1.8–3 m and crown clearance to 2–3 m before
applying. The profile must still clear a standing player at the centre.

Passages and tunnels support straight, level X/Z routes 1–30 m long, inside one
flat room. Angled/bent/vertical connections, automatic wall cuts, ramps, stairs,
floor regions and unsupported landings refuse with feedback. Existing walls,
props, authored door poses and other tunnels are checked before admission.
Dynamic movement still needs Play validation. This is architectural passage
geometry, separate from decorative HVAC assets.

All four tools use the ordinary validated source/history/save system. Cancel
restores the source scene; Apply is atomic; repeated editing of the same record
regenerates deterministically. Safety uses the same generator constraints and
collision pieces, reports crouch clearance, and offers no destructive automatic
generator repair. Existing angled geometry is preserved.


## Light circuits and preview

Choose **Lighting → Circuits / preview**. Check one or more fixtures or
choose **Paint** and click fixtures in the scene to toggle membership.
Return to the assignment sheet to review the list. Opening a linked fixture
or its switch selects that circuit's members. Choose a fixed prop in the
right column or **New switch** to mount a switch on a wall. **Assign switch**
links the checked fixtures in one Undo step. Esc cancels a pending paint
selection without changing the saved assignment.

Assignment makes the fixtures switchable. A fixture with multiple apertures
still has one controller. Power affects the light reaching the room and the
emissive face. The lighting tier controls shadow and probe budgets, leaving
the circuit's membership and gameplay unchanged.

**Unlink** removes the checked fixtures from their shared group. Assigning them to
another switch reassigns them; a switch with no remaining members loses its circuit
reference. Deleting members or switches, undo/redo and save/reopen use ordinary
document history. Adopting a prop with existing interact/toggle or set-light actions
for these same members removes those duplicate light actions and preserves sibling
actions. Other custom event/script ownership is validated, never silently overwritten.

Native circuit power gates the existing flicker pattern. An off switch stays off
through later flicker requests; switching on resumes the current requested pattern.
The flicker form still owns one generated module per controller. Membership changes
retarget that generated controller atomically; joining conflicting controllers asks
the author to disable one. Custom edited/shared modules retain their existing
ownership refusals. **Preview off** temporarily shows the scene with the
chosen fixtures off. **Restore and edit circuit** returns to the assignment
sheet. Esc restores the original lighting and view. Use **Test Map** to
exercise the game events.

A compatible power, colour or intensity edit can reuse the installed
geometry. Other edits prepare an updated scene on the preview worker.
A newer edit, cancellation or undo invalidates older results. Previewing a
change leaves the saved files and published packages alone.

### Utility props and HVAC

Use **Assets → Props** to place a passive prop. The Backrooms utility kit
includes six HVAC modules. Select one and open **Tools → Duct joins**.
Choose a source end and direction or target, preview the framed result, then
Apply one reversible pose. Green A/pink B guides mark outward end normals.
Joins require matching scale and preserve rectangular aperture orientation.
Use **Exact transform** for pitch, roll and height. These small ducts are
decorative and separate from crouch tunnels.

Five operational fluorescent variants appear in Add Light and use the existing
Mount and Circuits workflow. Passive prop versions and static utility
doors are labeled explicitly. The editor viewport is silent; Play owns local
HVAC playback. See the [kit guide](../assets/references/backrooms/phase6/INTEGRATION.md)
and its non-release showcase for placement, collision and source conventions.

## Room prefabs, styles and prop variation

Open **Tools → Surface grime / reuse** in either workspace. Select
one room before opening it for capture or styles; select a room or one fixed prop
for variation. The sheet names its scope. Every operation first shows a private
preview; Apply enters one ordinary undo step. Esc/Cancel discards it. Show all
layers and leave isolation for these scoped edits; locks remain authoritative.
Stale source, invalid assets or unsafe geometry refuse without consuming history.

**Room prefabs.** Name and Capture a furnished rectangular room or corridor, then
Apply the source capture. Choose its saved source, minimum-corner X/Z destination,
and Linked on/off; Preview stamp and Apply. The next X destination advances by
one room width plus two metres, so another stamp is ready. A stamp selects its
room only on commit. Sources are map-local editable JSON, retained by ordinary
save/reopen and project source export/recovery. No extra source file can go missing
because a working directory changed.

Capture includes the room and local tunnels, contained straight and diagonal
walls, openings, recesses, surrounds and trim, rectangular/circular pillars, fixed furnishings,
interactive doors and ceiling/wall fixtures. It retains real catalog assets and
self-contained native circuits; each stamp receives its own entity and circuit
identities. A diagonal wall must fit inside the captured room. Unsupported
global geometry or gameplay content, partial carriers,
ambiguous overlapping rooms, moving/fitted/scripted props, script bindings and
flicker-owned fixtures receive a specific refusal. This bounded tool translates
X/Z, preserves elevation and does not generate a layout. Sources have at most
512 members, 32 named sources and 128 linked instances per map, within the shared
scene/source budgets.

To change a source, edit its original room and Capture again with the same name.
Select any member of a linked stamp and choose **Update linked**, inspect, Apply.
Updates merge unchanged fields from the source while retaining instance overrides,
removed fields and deleted-member tombstones. Nested objects merge by field;
arrays such as openings and bindings are coherent overrides. Source removal of
an unchanged member removes it; a modified removed member survives independently.
A manual Duplicate creates an independent copy. Shared-loader validation rejects
an incompatible combined edit atomically. A missing source never deletes placed
geometry: restore its source or **Detach linked instance**. Detach preserves the
current geometry and overrides, including when a source is missing. An instance
with a deleted carrier must detach its surviving members.

**Room styles.** Office, Worn and Home presets cover wall finishes, floor,
ceiling, existing trim and ceiling fixture family, with independent category
checkboxes. Only inward wall faces in the selected room change; crossing walls
require a deliberate split first. Boundary trim shared with an exterior or
neighbor is retained. Props, geometry, openings, fixture power and circuits stay
in place. Existing resolved fixture positions are pinned against ceiling-grid
changes. A finish that would add/remove implicit catalog trim refuses with advice
to author explicit Automatic wall trim or turn Walls off; styles never silently
change the trim geometry. Local floor accents and unrelated content are retained.

**Prop variation.** Enter an unsigned 64-bit seed, yaw radius (0–180 degrees),
uniform scale fraction (0–0.5) and maximum sinking (0–0.25 m). At most 128 fixed
scenery props are considered; active, fitted and circuit props are counted and
skipped. Each first application saves the original pose fields. Seed changes use
the same baseline, including A/B/A replay; they do not accumulate rotation,
scale or sinking. Restore base recovers the original authored fields. Keep current
base adopts manual pose edits or current variation for a new baseline; it keeps
all geometry and drops only the old variation metadata. Both are previewed,
reversible source edits. Manual edits to a saved varied pose otherwise refuse.

**Protect baseline standing clearance** samples the actual supported floor at
0.2 m spacing, plus the exact spawn, with the shared 0.4 m player radius, 1.8 m
standing height, real wall/prop/generator collision boxes and authored door pose.
The collision broadphase supplies candidates. A proposed pose which blocks an
originally clear witness uses its baseline instead. Replays build from the same
baseline scope. Protected scopes are limited to 50 by 50 m and 65,536 witnesses.
This is bounded standing-clearance protection, not a continuous route proof:
sub-grid gaps, moving obstacles and future door poses still need Safety/Play.

Linked room carrier geometry overrides (position, dimensions, elevation, ceiling
profile or tunnels) require restoring the carrier or detaching before a linked
update. Surface and furnishing overrides retain their ordinary three-way merge.
This explicit refusal prevents updating children against the source's old carrier
frame after an instance room was independently reshaped.

## Contextual surface details

Select a room floor, rectangular wall, interactive door or vent object, then open
**Reuse tools > Surface details**. Choose Contextual/all, Floor-edge grime,
Vent stains or Subtle door wear. **Apply / regenerate** applies the configured
preset in one click and one ordinary undo step. **Preview details** shows a
private preview; Apply commits it, and Edit options/Esc/Cancel restores source.

Density/coverage and intensity are fractions in 0..1. Scale is 0.25..3,
variation is 0..1, and seed is an unsigned 64-bit whole number. Reopening restores
the scope's last applied values. Changing values alone never changes source.
Zero density clears unchanged generated details, keeping customizations.

Floor grime follows solid wall runs and stops at openings. Vent streaks sit
beneath wall openings; ceiling vent artwork and diffuser/vent props produce
condensation marks on the supported floor below. Ceiling-grid alignment reuses
the compiler frame calculation; world-space height chooses the receiving storey.
Unsupported upper-floor projections are refused rather than moved downstairs.
Thresholds and solid jambs
receive subtle door wear. Variation adjusts size and along-edge position within
this context. A scope with no suitable receivers explains the refusal.

The full rotated footprint must fit its carrier. Wall details reuse solid wall
coverage and opening checks and cannot move away from their feature. Floors
require one flat room plane and reject step/ramp/floor-region intersections,
including tiny interior recesses. Marks cannot bridge room boundaries, wall
stock or existing same-plane decals. Source positions remain on the exact
plane; the shared renderer supplies its 0.2 mm normal offset and depth bias once.

Floor, ceiling and wall decals use ordinary scene rows and viewport selection.
Use Pose/numeric fields to move, resize or spin; Layers to lock; Delete, Undo and
Redo normally. Keep these fitted square sheets square when resizing. Floor
duplicates find clear supported space and become independent manual decals.
Ceiling artwork requires deliberate placement. For a `ceiling_grid` decal,
the editor checks the panel centre and the combined tile and decal rotation.
**Safety check** locates decals that span a ceiling step. Move, turn or
resize the decal to keep its four corners within 5 cm of one height before
Test or export. The source retains the entered position and angle.

The carrier stores `editor_surface_details` baselines/parameters; ordinary
decals identify their group/slot through `editor_surface_detail`. Reapplying
replaces only exact unchanged generated records. Manual pose/material/opacity,
lock and unknown-field edits survive exactly. Deleted slots remain tombstones.
A/B/A parameter replay is deterministic. Manual copies strip ownership.
Selecting a generated mark reopens its original scope; if that carrier was
removed, the mark remains manually editable. Other scopes and unrelated
authored details remain, and overlapping new candidates are skipped.
Saved placement-intent protections may refuse automatic changes.

These are ordinary `decals[]` using the shared material, lighting and native
renderer. PNG or WebP textures with straight alpha provide artwork; `opacity` multiplies straight
alpha through the existing blend pass. No architecture, collision, opening,
fixture, circuit or emission is added. Atomic save/reopen, history and editable
project export/recovery retain ownership and customizations. A scope admits at
most 1024 owned slots and 4096 edge samples; use one wall/vent for larger scenes.
The controls remain modular within Reuse. Normal tests require no full-map build.

## Gameplay checkpoints

Turn on **Gameplay saves** for the selected level in **Project/Export**.
**Tools → Props / sounds / signs → Checkpoint volume** adds a named amber
trigger. Use its transform and event controls as for any other trigger.
Check persistent saves and Continue in the player with an exported project.
Gameplay checkpoints cannot capture inactive placements or actors configured
to start inactive. Use scoped resets within the current play session.

## Spawn and test here

To change where players start, choose **Tools → Player start** or **Map
settings → Start pose**. Enter the coordinates and facing, or choose
**Pick floor in scene** and click a supported floor. **Face camera
direction** sets the heading. The editor checks standing clearance and
support on the chosen storey. These changes use Undo and Save. **Test Map**
lets you verify the start before building.

The **Play Here** button beside Test Map is available in both control modes.
Choose **From camera** (Cmd/Ctrl Shift P) to retain the editor camera's actual
eye, yaw and clamped pitch. The camera must have standing clearance and be
within one walking step of standing height above a real floor. Choose
**Choose a floor** and click a visible floor to stand there with the same view
direction. Esc cancels the picker. Walls, doors, fixtures and props block floor
picks; points in voids or without standing clearance report a reason.

The temporary pose lasts for one [Quick Test](#quick-test). Press **Esc**
to return to your edits. **Test Map** still starts at the authored spawn.

## Elevators

The **Build > Elevator** placement tool fits a doorway to the actual wall face
and automatically chooses its facing direction. The preview and click share
that fitted pose, including off-grid wall positions. It creates/fits the host
opening in the same undoable edit and refuses insufficient room gaps, occupied
openings, thick host walls and cabin/ceiling intersections with an explanation.

To link two placed cabins, select the first, choose **Link** and click the
second. **Esc** cancels a pending link. Use **Tools → Elevator links** to
edit a cabin by ID, door-centre X/Z, yaw, initial stop and speed (0.25 to
4 m/s). **Destinations** edits each landing's world Y, label and optional
project level and arrival lift. Create that arrival lift first. A new numeric
record starts with two stops. Remove the second if you only need the
initial local landing. Keep that first landing.

Numeric entry needs a clear shaft and matching hall opening at the exact
authored pose. Use **Build → Elevator** for automatic fitting. Preview and
apply the complete record as one edit. Test local rides, doors and positional
cues in **Test Map**. Use a complete project export in the player for
cross-level destinations.


### Elevators embedded in pillars

**Build > Elevator** fits its entry to the selected wall or pillar automatically.
Wall depth alone does not reject placement. A sufficiently large rectangular
column or circular pillar is hollowed for the actual cabin and sliding pockets;
a smaller pillar or a gap that intrudes into an adjacent room is refused with
**Not enough space**. Circular hosts receive a flat fitted entrance and a curved
shell. The edit saves ordinary architectural pieces and the elevator together;
one Undo restores the original solid host. Existing links and other rooms are
preserved.

## Advanced live cinematics

**Tools → Cinematics** edits ordered Move, Follow, Orbit, Wait and Script
steps on a sequence. Use a player trigger or an interactable prop as the
controller. Set the motion target separately from the look-at target for a
tracking shot. A prop interaction spends Once only on success. Capture start
and end views for a Move, choose a completion destination, preview, then
apply as one undoable edit.
Use **Test Map** for camera and NPC behavior. To check a level change, use
**Export complete project** and import it in the player.

## Single and paired hollow-metal exit doors

In the Doors browser, choose **Hollow-metal exit door** or **Hollow-metal exit
door pair** and select **Place**. This creates a complete compound prop at the
view target. You can also choose either model in Props and use **Place**.
Select its prop entry for position/yaw/uniform scale, fit the specified actual
wall opening and use Test. Existing slab style choices remain unchanged.
Active-mechanism model replacement is refused to preserve authored wiring.


## Numeric walls and native creature drafts

**Tools > Geometry / stairs > Wall: enter coordinates** provides minimum-corner
X/Z, X/Z extents, world base Y, optional height and wall material. Preview,
Apply, Cancel and the ordinary scene selection/transform/history/save paths are
shared with the existing pointer Wall tool; pointer placement remains available.

For a selected **Feltling** or **The Tall Guest** catalog prop, **Object settings >
Components > Native creature** opens its complete controller draft. Apply
commits one undo step. Preview and Cancel retain the source. Enabling explicitly
shows `Solid: false`; conflicting motion/physics owners are refused, never
removed. **Remove controller** removes only that capability, subject to reference
validation. Scene deletion remains separate.

Feltling fields include mode, optional conversation look-at, optional guide stop
and resume distances, named routes and world-space feet points. Blank distances
retain 10/6 m; 20/20 pauses only strictly beyond 20 m and resumes at or below 20 m.
**+ Row / - Row** add/remove routes; **+ Point / - Point** edit the selected
route. Select a route ID to reorder routes, or a feet coordinate to reorder its
points with **Up / Down**. Field paths identify zero-based route/point indices.

Tall Guest **Patrol / Prey / Passages** chooses the list; **+ Row / - Row**
adds/removes entries and **Up / Down** reorders the selected entry. Prey rows cycle
through existing native Feltling IDs. Passage rows expose stable ID, entry/exit
feet coordinates, crouch-only and optional protected min/max bounds. Protected
bounds are required for crouch-only links; the existing Guest exclusion and
posed-clearance rules remain authoritative. All list limits and native ownership
checks use the existing engine admission path. No hearing or speed controls are
introduced.

## Numeric stair shafts and fixtures

**Tools → Shaft**
accepts one-based lower/upper Room numbers and a world-space rectangular footprint.
Preview cuts both selected floor/ceiling planes, preserving their other sections,
and adds one tall lower-floor carrier with the upper ceiling. Apply is one undo
step. It refuses out-of-room cuts, intervening storeys and overlapping walls,
props, fixtures, doors or existing walking modifiers. Other isolated stairs are
retained, so separate shafts can be built in sequence. This operation creates
only the shaft: author flights, landings and protective rails explicitly.

Staircase > Page > Ascend to minimum X/Z = true reverses a flight. X/Z are
still its minimum corner, sizes/rise remain positive, and Room-relative Y is
still the foot's height. Omitted/false preserves existing maps. Width/depth
choose the long axis as before. Use several flights with different footprints
and edge-to-edge raised landings for turns; first cut the stacked rooms so
all flight footprints share one carrier floor. Check player, carry and Guest
clearance in the actual authored map.

Tools > Props / sounds / signs > Light: enter coordinates creates a fixture
through the normal Preview/Apply form. X/Z and explicit world ceiling Y select
an exact storey; blank Y follows the first containing room's ceiling. Fixture
uses its catalog ID. Blank Power and Range use defaults. Page exposes yaw
and alignment. **Tools → Fixture details / light settings** edits existing
records using the record arrows or creates another with **New**.

## Player health rules

Health is opt-in and disabled by default, including in existing maps. Open
**Project/Export > Game Modes > Health, recovery and display** and turn on **Enable health for this map**
to activate it. Disabled maps do not process damage, regeneration, hit protection,
health-kit actions or health HUD, and zero dormant HP cannot block walking.

Use the remaining controls to configure automatic regeneration, health kits,
and **Show player HUD** independently. Turning off the HUD leaves health and
tools unchanged. When shown, it includes the hearts and a flashlight status
only while the light is on.
Regeneration rate is HP per second; delay is seconds since the latest damage.
All numeric values must be finite and non-negative. Hit protection sets how
long further damage is ignored after a hit (seconds, default 0). Normal player health is
6 HP (three hearts), with 1 HP represented by half a heart. These settings use
ordinary map save/load and undo/redo, including maps created before health rules
were available.

To wire a health kit, select a prop or trigger and open **Capabilities > Events /
scripts > Actions / scripts > Add action > Health kit / heal player**. Choose
1–6 HP. An Interact event automatically supplies the prop's interactable
capability. The action heals instantly only when the map allows health kits.
Use the event's **Once per reset** option for a one-use station; repeated events
otherwise remain reusable. This action does not create or remove a pickup mesh.

Health rules apply to the selected map and can be reused through
[Game Modes](#game-modes).

Player maximum and starting HP are separate whole-number settings in **Project/Export >
Game Modes > Health, recovery and display**. Select an NPC, open **Capabilities > Entity health**,
and choose **Customize health** to edit that individual's maximum and starting HP.
**Use default health** removes the override. Human NPCs default to 6 HP.
An unconfigured encounter zombie starts at 18 HP. An authored override, such as
the encounter lab's 4 HP zombies, takes precedence. Enable **Immortal** on the
entity's health override to ignore health actions without changing its other
capabilities. Encounter templates must remain mortal.

Maximum HP must be positive and starting HP must not exceed maximum (range
0–65535). Zero starting HP is dead for a mortal actor. Raise maximum before
raising starting HP and lower starting HP before lowering maximum. A source
override is `{"component":"health","max_hp":4,"starting_hp":4}` in the entity's
components. Add `"immortal":true` to that component for immortality. These edits
use normal save/reopen and undo/redo.
The HUD draws half-heart units up to 40 HP and an exact HP counter above that limit.

Quick tests use the same local player mannequin and head-attached death view as
the packaged player. The body is hidden in first person. The saved player colour
preference is read when starting a test; it does not become map data. Starting
with zero HP on an enabled-health map enters ragdoll death immediately. Stopping
the test retires that body, and starting another test creates a fresh session.
NPC ragdolls and the other final-package-only features listed in the test notice
still require packaged validation.

## Player tool inventory

Open **Project/Export > Game Modes > Crowbar**, then enable **Give player crowbar**.
The crowbar is off by default. Set damage in whole HP, reach in
metres and swing speed in swings per second (including recovery). Allowed ranges
are damage 1–65535, reach 0.1–4 m, speed 0.25–5/s. Changes use ordinary undo/redo
and save/reopen. Granting a tool does not enable the separate health rules.

In **Test Map**, `1` holsters/redraws the crowbar and one left click starts one swing.
A carried physics prop is safely dropped first on that same click; with the
tool holstered, left click keeps its normal throw behavior. Holding a button
does not repeat attacks, and clicks during recovery are not queued. The small
first-person hand/forearm uses the player's saved colour. Stopping or restarting
a test discards its temporary inventory/swing state. NPC death reaction policy
is separate from the HP changes; this step adds no automatic NPC defeat behavior.


## Game Modes

Open **Tools > Project / export > Game Modes**. This section edits the selected
map using the same Undo, Redo and **Save Map** controls. Opening it leaves
the current rules unchanged.

1. Choose **New mode (walking defaults)** for a fresh rule set, or keep the current
   map's existing settings. New modes start with health off, no crowbar and
   3.75 m/s walking speed.
2. **Name and movement speed** gives the mode a recognizable name and sets speed
   from 1 to 10 m/s. Crouching keeps its one-third ratio. A mode's speed overrides
   the player's default speed on that map; maps without a mode keep their previous
   behavior.
3. **Health, recovery and display** exposes explicit health enablement, starting
   and maximum HP, regeneration, health kits and hearts. The next page contains
   regeneration rate, delay and hit protection. Health remains off until enabled;
   a hidden display alone does not disable health. One HP is half a heart.
4. **Tools** grants the crowbar or starter pistol. It also controls crowbar
   damage, reach and swing speed. Set health under **Health, recovery and display**.
5. **Save as named preset** stores these settings in your personal mode library.
   **Choose saved preset** copies one to the current map. **Update named preset**
   replaces the library version with the same name; existing maps are unaffected.
   Rename first to make another preset. Library saves are separate from map Save
   and map undo history.
6. **Save Map** writes the level and its mode copy into the project folder.
   Test Map or build the map as usual. Presets are never looked up by Play.

Mode copies live in `game_modes/` alongside `levels/`, and complete project
exports/source recovery retain them. They are immutable snapshots; earlier
revisions can remain on disk, while export includes only currently selected
copies. Do not edit a snapshot separately: the editor checks it against the saved
map and refuses conflicting changes. Edit the map's Game Modes fields instead.
Personal presets live in the Places user-data `game_modes/` folder (up to 128).

This version has no dedicated mode import/export UI, mode-specific Luau
rules or arbitrary modifiers. Existing general map scripts remain
available separately; they are not included in these presets.

### Prop Hunt

Place a few stationary props. Open Commands, search for **Prop Hunt** and
choose **Enable Prop Hunt**. Set the head start to 5–300 seconds and the
hunt to 10–1,800 seconds. The defaults are 30 and 180 seconds.

1. Under **Disguises**, search the models already placed on this map.
   Choose up to 64 installed models. **Details** explains rejected
   placements. Fixed structures, moving objects, active mechanisms and
   animated meshes cannot serve as disguises.
2. Under **Team starts**, add a Hunter and a Prop. Use **Pick floor** or
   enter X and Z. Set the facing, inspect the footprint and choose
   **Apply start**. A second pair allows up to four players. Give each
   Prop a clear walking route to a copyable object and enough space to
   assume its full size. Keep a normal player start for **Test Map**.
3. Use **Check setup** to review blockers. You can save an incomplete
   draft. Turn off Horde, player health, starter weapons and gameplay
   saves. Clear encounters and outgoing transitions. **Build Map**
   [checks the routes and visible models](MAP_COMPILER.md#prop-hunt).

The mode copy stores durations and the allowed catalog IDs. Positions and
facing belong to each level. Changes use the same history as the scene.
Test Map lets you walk the room. Open the built map in the game to
[host a round](GAME.md#prop-hunt).

### Starter pistol

Open **Project/Export > Map settings > Tools** and enable **Give player starter pistol**.
The player starts with 10 loaded and 10 reserve rounds. Place **Starter Pistol
Magazine** from the prop catalog to add 10 reserve rounds on contact. The ammo
readout appears above the health display. In Play or Quick Test, click to fire,
press **R** to reload, and press **2** to holster or draw the pistol. **1**
selects the crowbar when the map grants one. The developer console supports
`/pistol-ammo off|reserve|magazine` for the current run.

For a navigating mannequin, open **Capabilities > NPC pistol** and choose
**Give pistol**. For a spawned mannequin, select its spawn point and open
**Object settings > Template NPC pistol** to edit the shared template. Enable
firing and enter explicit NPC instance IDs, such as `["hall_guard"]`. An empty
list gives the actor a hold pose with no firing targets. The NPC fires only at
listed living NPCs with a clear line of sight.
