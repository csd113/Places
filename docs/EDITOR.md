# Places Editor

Open `maps/projects/ragdoll-lab` in a source checkout. Try **Test Map** to walk
around, then follow the [build and play walkthrough](ARCHITECTURE.md#one-walk-through-the-whole-system)
to try the mannequin interaction in the player.

| To do this | Choose |
| --- | --- |
| Walk through unsaved changes with live lighting | **Test Map** |
| Start at the camera or a floor you select | [**Play Here**](#spawn-and-test-here) |
| Save the editable source | **Save Map** |
| Save and compile the selected level for the player | **Build Map** |
| Include all levels and their editable sources | **Project/Export → Export complete project** |

## What belongs to the editor

Choose **Build/Edit Levels** from the static game menu or run the editor
directly. During a game handoff, `--notify-ready` writes `ready` on its own
line to stdout after the editor initializes its window, renderer and tools.
Diagnostics then go to stderr. A direct launch needs no handoff arguments.

The editor owns documents, undo history, selection, panels, numeric input,
preview jobs, the embedded test session and the compiler process. It reuses
the engine scene, validation and renderer, and it reuses shared Map Compiler
preparation for previews and Quick Test. Final package publication goes through
the compiler executable, not a second writer.

[`Document`](../src/editor/document.rs) keeps both the authoritative raw JSON and
a typed [`LevelDef`](../src/engine/level/mod.rs). Edits are applied to the raw
source and validated before they enter history, so unknown authoring fields are
preserved while supported fields stay typed. A project can hold several member
levels; switching levels keeps their histories and dirty states.

[Focused edits](../src/editor/focus.rs) check locks first. An exact match of
the raw collection preserves every protected record, including duplicates.
When a collection changes, the editor counts each protected value before and
after the edit so reordering cannot conceal a removal.

The [control layout](../src/editor/ui.rs) runs for each input event and again
when focus needs reconciliation. `ui::hits` applies the same anchors, clipping
and display scale as `ui::build` but skips vertex generation. The displayed
frame uses `ui::build` after the event queue and window updates.

The editor's own source is under [`src/editor/`](../src/editor/). The shared
engine is under [`src/engine/`](../src/engine/); normal editing does not start
the game's frame loop.

## Saving and building

**Save Map** validates the selected raw document, checks source and manifest
conflicts, and replaces the file atomically. `places.project.json` remains the
project map; level files remain ordinary level JSON. A save never silently
rewrites the manifest.

**Build Map** saves dirty levels and runs the selected member build.

```sh
places-map-compiler build <project> --level <id> --out <sibling.placesmap> \
  --asset-root <assets> --events --progress off
```

The editor displays compiler events for one job at a time. The compiler
prepares one neutral world per level. All quality settings share that
world. The editor or player renders it. A failed publication preserves
the previous package.

After a successful build, choose **Open Map Folder**. In the standalone player,
select **Explore → Import file** and open the resulting `.placesmap`.
Check final lighting and [LAN play](GAME.md#lan-play) there.

**Test Map** and **Play Here** use the same snapshot as the script checker,
including unsaved script buffers. The [preview worker](../src/editor/viewport/preview.rs)
prepares this snapshot without a package or a player profile. Press **Esc**
to discard the simulation and return to your edits.

The [worker](../src/editor/viewport/preview/reuse.rs) captures the visible
scene, materials and asset inputs. It keeps one previous build within its
budget and can borrow a larger build while the viewport displays it.
The budget includes scene and dependency keys. If those keys alone exceed
the limit, the next geometry request starts fresh.
It checks for a complete match and handles lighting updates. For a changed
scene the [engine](../src/engine/render/common/preview_cache.rs) checks
the mesh and prop dependencies before reusing any part. Opening a document
rechecks assets even over a resident lighting draft. The worker compares
the decoded file contents of packed models and appearances, including
the electrical panel's moving parts and conduit models. A fitted escalator
can be reused only while its source model still matches. Edit shows
a placed magazine as a static model. Test gives the pickup to gameplay
when the starter pistol is enabled.

## Map presentation locks

**Project > Map settings** contains two independent map locks:

- **Visual style: map lock** — `unlocked`, `Standard`, `CRT`, `Legacy` or `VHS`.
- **Texture filtering: map lock** — `unlocked`, `Low`, `Medium` or `High`.

`unlocked` is not a synonym for Standard or High. It leaves each player's saved
setting in charge. Choosing Standard or High explicitly writes a lock with that
value. The authored data is `LevelDef.presentation`; it is saved in the level
JSON and copied into the compiled manifest. Old maps with no `presentation`
field open and play as unlocked.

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
  [`src/editor/test_session.rs`](../src/editor/test_session.rs)
- Compiler/player process jobs: [`src/editor/process.rs`](../src/editor/process.rs)
- Map presentation resolution: [`src/game/presentation.rs`](../src/game/presentation.rs)

External links below to older revision reports are historical evidence, not the
current contract. The current contracts are this guide, [ARCHITECTURE.md](ARCHITECTURE.md),
[ENGINE.md](ENGINE.md), [GAME.md](GAME.md) and [MAP_COMPILER.md](MAP_COMPILER.md).

## Day-to-day reference

Project/Export > Package version edits the distributable's numeric `major.minor.patch`
release. It starts at `1.0.0`, is saved with project metadata and survives complete
export/source recovery. Increase it when publishing changed content. Build/Export
silently stamp the actual Places version; Explore details show the package release.

Run `places-editor` with the external `assets/` payload described in
[INSTALLATION.md](INSTALLATION.md). First-person quick testing runs entirely
inside the editor. Keep `places-map-compiler` beside it for final builds and use
`places` to check exported projects. Compiling the applications requires no maps.

```sh
/path/to/places-editor /path/to/project
/path/to/places-editor --new /existing/parent/my-room
/path/to/places-editor /path/to/project --level entry \
  --compiler /path/to/places-map-compiler
```

All tools share installation/user-path resolution and preserve the launch
directory. Use `--asset-root` or `PLACES_ASSET_ROOT` for assets and
`--compiler` or `PLACES_COMPILER` for the compiler. The standalone
`PlayJob` API supports a separate player path (`--game` or `PLACES_GAME`).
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

**Open Map** lets
you choose an existing project folder, a standalone JSON map, or a source-bearing
package.
To build a loose map, choose **Open Map > JSON map or .placesmap** (or
**Paste map file path**), choose the JSON, confirm a new project
folder, then click **Build Map**. It writes the `.placesmap` next to the
project's level JSON, leaving the original JSON alone. Current
`places-level` revision 1 files are copied unchanged. Legacy JSON with no
`schema` and `format_version: 3` gets the current header in the imported copy.
Other legacy versions are refused. If the map needs other maps or scripts, open
its owning project instead. **Project/Export > Import JSON map** adds a standalone
source to the current project instead of creating one.

To update a `.placesmap`, choose it from the same **Open Map** menu. Complete
projects made with **Export complete project** open in a temporary editor
workspace. Opening doesn't change the package. Make your edits, then click
**Update** or **Save Map** (Cmd/Ctrl S) to build and atomically replace it at
the same path. No additional project folder or backup is kept after a normal
close. A job stopped before publication preserves the original package. If the
file has changed outside the editor, reopen it before updating.

The editor accepts complete project archives (project format 3, member format
2) targeting this version or Places 0.13.1, when the embedded authoring sources
pass current validation. Older prepared records are not made playable by
opening them. An update rebuilds the package for this Places version.
A single-map **Build Map** package doesn't contain exact editable sources.
Open its original JSON or project folder, or ask for a complete export with
sources. The editor can't safely recreate authored placements, scripts, or
assets from compiled records alone.

The default destination is in the user's `projects/` folder. `--new` requires
a new path. The starter contains a six-metre room and a built-in light.

| Control | Action |
| --- | --- |
| Left click geometry or a scene row | Select; outlined bounds/axes show selection |
| Right drag / middle drag / wheel | Orbit / pan / zoom |
| Hold right mouse + W/A/S/D/Q/E | Fly forward/left/back/right/down/up |
| F or Frame | Frame selection, or the scene if nothing is selected |
| Numeric fields / adjacent minus and plus | Set position, dimensions, yaw, prop pitch/roll and uniform scale |
| Arrows / Page Up, Page Down | Move selection on X/Z / Y |
| R / plus, minus | Rotate / scale selection |
| Grid / Snap / Step | Show metre grid, enable snapping, cycle transform step |
| Cmd/Ctrl S, Z, Shift Z (or Y), D | Save, undo, redo, duplicate |
| Delete / Backspace | Delete, provided semantic references remain valid |
| Cmd/Ctrl N, O, B, P | New, open, final build, first-person test in editor |
| Esc | Return from testing, cancel placement/numeric entry, or close a popup |
| Tab / Shift Tab, Enter | Focus next/previous visible control, activate focused control |

Click a value, use Cmd/Ctrl A to clear it, Enter to apply, Esc to cancel.
The 3D grid has one-metre spacing independent of the snap step. Its height
follows the placement start, then a selected room floor or wall base, then
the walkable surface at the camera target, with zero as the fallback. The
editor clips the grid to the visible workspace and fades distant lines.
Rooms/walls use minimum-corner coordinates and axis-aligned footprints. Their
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

Save validates the raw authoritative scene and uses an owned sibling temporary
plus atomic rename. Unknown fields remain intact; the manifest remains byte-for-byte during scene saves. Explicit Project metadata operations save edits first and atomically publish the changed manifest.
Unsupported versions, duplicate keys, numbers that cannot be preserved exactly,
external source/manifest changes and unsafe paths are refused. Per-level histories
and dirty states survive switching. Close/New Map/Open Map with unsaved changes offers
Save, Discard, Cancel; failed saves retain edits. Places editors share a project
writer lock from conflict checks through publication. If the project is busy,
retry. A stale source must be reconciled before saving. Other programs do not
necessarily honor the lock. Save-all preflights visited sources, but a later
failure may leave an already saved subset. The save error lists those paths
and any newly published game-mode copies separately. Open **Error details** in
the footer to read the complete save or build error. You can return to it after
editing or dismiss it when resolved. Numeric and Project input errors appear
next to the active value so you can correct it and retry.

Build Map saves all dirty levels and compiles the selected source to its sibling
`.placesmap`. One job runs at a time. Save is unavailable during compilation;
further edits remain in memory. The footer identifies the job and current
stage. Elapsed time covers the job. Counts and percentages measure the
current stage when a total is available. Success requires confirmation of
publication and a successful compiler exit.

**Details** distinguishes the selected level (including a stale-row build,
which keeps other level outputs) from complete-project export, validation and
source recovery. Feedback and **Cancel build** remain visible above editor
popups. Cancel requests
safe cooperative shutdown with a bounded kill/reap fallback; the job stays active
until the compiler is reaped. A job stopped before publication preserves any
existing package. A late request preserves a confirmed publication or reuse.
The editor checks the terminal event against the process exit code and matches
the reported output path on success. A missing or contradictory result leaves
the job unconfirmed even if the file exists. The editor keeps the diagnostic
and destination path so you can check the package before retrying.
Source files saved before compilation stay saved.

The editor records the last successful and failed builds separately in the user-data
`diagnostics/` folder in `editor-build-success.json` and
`editor-build-failure.json`. Each receipt includes the observed job
progress and the compiler result or failure.

After a build, export or package update fails, **Error details** keeps that
run's diagnostic. **Copy log** copies a text report and
**Export Error Log...** opens the system save dialog. Choose a new `.txt`
filename. The editor refuses to replace a file. Cancelling keeps the details
open. The report uses the displayed failure, its last compiler update and
relevant diagnostics captured for that job. Nothing is sent automatically.

A selected member with project transitions needs its siblings for play.
Choose **Project/Export → Export complete project** to include the linked
levels and their exact editable sources. For older source-bearing projects,
use **Open Map**, recover the editable project and export again. A
compiled-only legacy map requires the original source.
Finish/cancel builds or stop play before switching levels/projects or closing.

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

- **Props** has **Place** for a new prop at the view centre and **Replace** for
  an eligible selected prop. Built-in mechanisms use their native placement
  tools or arrive as complete presets. **Physics** opens the Physics Prop form.
- **Materials** has **Apply** for the selected surface. Assets > Surface and the
  room's Material chooser let you switch between the floor and ceiling. A wall
  face chooser applies to that face and offers **Inherit wall material**.
- **Lighting** and the fixture chooser have **Place** to start pointer
  placement. Click a room floor for a ceiling housing or a solid wall face for
  a wall fixture. **Apply** changes the fixture family on a selected light at
  its existing position. Use **Mount surface** when changing its carrier.
- **Doors** has **Place** to fit a chosen slab style to a wall or doorway, and
  **Apply** to change the selected door's style. Complete exit-door and shutter
  presets have **Place** at the view centre.

Finish or cancel an active placement before starting an asset action. A
successful edit adds one Undo step. Search edits only while its field has focus.
Wheel paging applies within the catalog, while the map wheel still zooms.

The right dock shows only the selected object's relevant dimensions, material,
prop pose, light power/range/RGB/mount, or door style/swing. **Advanced** discloses
remaining pose fields and specialized settings; **Exact transform** opens the
validated precision sheet. **All tools** (also **Tools** in the top bar) retains
geometry, surface grime, reuse, components, attachments, scripts, navigation,
circuits, safety and project export. **Scene** opens a searchable, paged object list;
**Layers** retains hidden/locked/isolation controls. Neither competes with the map
as a permanent object list. Tabs, catalog presentation and Advanced disclosure
preserve unfinished placement drafts and do not create document history.

The **Basic / Advanced** button next to **Places / Editor** shows the active
workspace mode. Use it to switch between guided defaults and precision forms.
Workspace mode and the inspector's disclosure each keep their own state.
Undo/redo, save status, Test Map, Play Here and Build Map remain in the top bar.
**Open Map Folder** opens the selected project map source's actual parent folder.
When a source-bearing `.placesmap` is open, it opens the folder containing the
original package instead of the temporary editable workspace. It is unavailable
without a map, and a missing or moved source, package or folder is reported
instead of opening an unrelated directory.
The narrow footer contains grid/snap/step, view mode and current feedback;
**Help** holds the longer shortcut guide. Tab/Shift Tab focus visible controls,
and Enter activates the focused control; hidden Advanced controls lose focus.
The charcoal/slate panels use restrained teal selection cues and visible focus
outlines. These bitmap controls do not imply screen-reader support.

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
stage. Cancel rejects obsolete responses. If the Document is still resident,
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
ducts own automatic HVAC and legacy HVAC emitter actions stay silent. Other
authored sounds keep their source identities, spatial settings and stop
controls. Returning to editing clears all Test audio. The sound chooser's
quiet three-second preview remains separate. Use the player to check the
complete export.

## Developer diagnostics

Compiler `build --events --progress off` emits versioned NDJSON `started`,
`progress`, `finished` events on stdout. Final outcomes are `success`, `failed`,
`cancelled`; success carries `BuildReport`. Diagnostics use stderr. Keep stdin
open while building; send `{"command":"cancel"}` plus newline, or close stdin,
to cancel. Neither UI nor event consumers scrape human terminal output.

For developer evidence, `--capture-dir /existing/directory` enables F12 numbered
PNG framebuffer captures without overwriting existing files. These are evidence,
never map assets.
`--verify-script /absolute/script.json` runs an explicit bounded native acceptance
sequence through the ordinary editor event handlers, with actual framebuffer
captures and document/state checkpoints. This permits repeatable native checks
and is inactive during normal editing. Use `wait_test` to require a running
embedded test. Checkpoints expose `runtime.active` and `runtime.preparing`.
Scripts written for the retired external launch must replace `wait_play`,
`play` and `pending_play` with these embedded test checks.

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

Build exposes **Room**, **Wall**, **Door** and **Doorway opening** beside the
viewport. Choose a fixture in Lighting and use **Place**. New Room reuses the adjacent-room draft: Preview and Apply
accept its room-height defaults, then the gold edge handles stretch it in place.
Build Map stays in the top bar. Tools opens scripts and navigation; Exact transform opens precise property sheets.

New maps start with an open floor, ceiling and light. In Basic mode, click a
floor and choose **Add perimeter walls** in Properties to enclose one room.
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

To draw manually, choose **Wall**, click
the start on the floor, move the pointer to preview, then click the end.
The segment follows X or Z and defaults to 0.20m thickness and the
room's ceiling profile. In the numeric fields, use the floor's world Y
as the base and leave height blank to follow that storey's roof. A height
value fixes the distance above the base. Snap uses the toolbar step and
nearby wall endpoints.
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
precise edits. Existing off-grid placements are not migrated automatically.

**Make Doorway** on a selected wall cuts an opening only. **Add Door** fits an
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

Select a room, then `Shape >` to choose a snapped world-space rectangular
opening or add an upper floor. A cut replaces the selected room with up to four
strips and removes **both its floor and its ceiling** inside the rectangle.
It preserves materials, tile frames and unknown record data in each strip.
Other storeys remain; a through shaft requires explicit cuts on each storey.
The upper-floor tool copies the footprint one room height above, retaining the
lower ceiling. Gable splits, occupied upper space, and ambiguous global walking
modifiers are refused. Connect storeys through a separate shaft/landings; ramps
and regions affect every overlapping room footprint and ramps cannot span
different room floor planes. These operations are one undo step each.

`Safety >` runs a bounded background review of the current revision. Findings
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

Construction/Safety is available directly in Simple and Advanced modes. It shares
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
warning. Unknown-size legacy props and unsupported geometry deliberately use
conservative contexts, which may reactivate a decision more broadly.

Every correction gateway, including the shared batch helper, skips ignored
issues and protects their placements/support context. An unrelated correction
that would affect protected context is refused for explicit review. Clearing a
decision is a separate authoring action; source validity checks always remain
active. Metadata details are in [the project and package contracts](ARCHITECTURE.md#data-that-crosses-the-boundaries).

`Add props / signs >` in Basic mode, or the scene-object creation sheet in
Advanced mode, includes **Add Wall Sign**. Click a rectangular wall's broad
face to preview and place the hub's existing decal; Escape or loss of
focus cancels the uncommitted preview. The sign sheet opens after placement
and through `Wall sign >` / `Configure >` on an existing vertical decal.
Choose the printed artwork (HOME, POOL, OFFICE, COSMIC LANES, LANTERN HOLLOW,
WINTER, BEACH, FRUTIGER AERO, CENTRAL HUB or PLACES). Lettering and the subtitle
belong to those committed images; the current decal format has no free-text field.

Smaller/Larger and the Width/Height inspector preserve the hub sheets' 4:1
ratio. The complete Pose sheet accepts both dimensions together. Position is
the world-space centre, and Spin is rotation in the wall plane. Facing chooses
the next cardinal wall normal and mounts to the nearest compatible wall as
one undo step. Mount to wall repeats alignment without adding another offset;
snapping affects tangent coordinates only. The whole rotated rectangular
footprint must fit solid wall coverage, including a continuous lintel across
opening slices. Unsupported curved/angled/end-cap mounts require explicit
source authoring. Manual transforms remain available for deliberate placement.

Wall signs use ordinary scene selection, move axes, lock/hide/isolate,
duplicate/delete, Undo/Redo and Save. Duplicate finds a disjoint supported
area on the existing wall plane, and safely refuses when none fits. Repeated Add clicks
cannot stack overlapping signs on the same wall plane. Moving a wall retains the existing attached-decal behavior, and
a locked sign prevents that carrier edit. The existing depth-biased decal
renderer, lighting, package dependencies and source recovery are shared by
editor, export and Play; no generated text texture or new sign prop is added.

`+ Environment / gameplay >` opens one focused creation sheet for built-in light
fixtures, ambient/positional sounds, entities, closed doors, triggers, regional
fog, ground fog and entity spawn points. Objects share the scene list, viewport
selection, numeric transforms and undo history. `Configure >` opens the selected
object's capability sheet; the viewport remains the central workspace when the
sheet closes. The model row of a prop opens the built-in model library. Choose a
tile and select **Replace** to update the selected prop.

Lights expose fixture family, illumination power/range/colour, separate visible
face emission, enabled state and runtime switching. `Ceiling / wall` selects a
compatible built-in housing. With Snap enabled, newly placed fixtures and props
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

Sound emitters have no runtime model. Choose an installed cue, gain, looping,
play-on-load and enabled state. `Positional` uses the emitter's world position;
turn it off for level-wide ambience. A cue's ambient/positional policy can be
overridden per emitter. Triggers can start a configured emitter, including its
loop policy. Sounds use the existing preloaded shared audio backend in Play.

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

Entity spawn points are visible movable markers, separate from live placements.
Choose a built-in prop or character, set **Model scale** and **Lifetime s**
(zero keeps the spawn alive until removal or reset), or select an existing
template. Set scale before choosing a behavior because the navigation body
uses the current model dimensions and scale. **Scripted character / animation**
adds an idle AI body and an animation component for Luau `navigate` and
`animate`. It uses the installed mannequin and Feltling walk clips or the
Tall Guest run clip. Reapplying the preset updates a clip-only animation
to the model's idle pose and preserves animations with playback settings.
Duplicated points share the template and receive
independent one-active-spawn groups. Editing a shared template affects its points.
A trigger's spawn action names the point; the ordinary shared entity runtime
creates and expires the instance. This wiring is reused by Luau and future game-mode work.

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
list transfers nothing. Wiring checks the saved destination. If you rename
a marker or change a latch later, `check-project` and export identify the
broken link and both maps. Use [Export complete project](MAP_COMPILER.md#project-builds-and-exports)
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

Open [Signal Lab](../maps/projects/signal-lab/places.project.json) for a
working example. Try the glassware, place the weight on the plate, then walk
through the lit doorway. An NPC dwelling behind the pane enables the timed
threshold strip. Entering and leaving the beam sets `cleared`. Moving the
weight away resets the counter and latch. Follow the arrow up the catwalk
to arrive at `dock` in Receiving. Blue rails there show the carried flag.

## Luau source workflow

`Scripts >` opens the selected map’s modules. Create/open/edit source, Save,
Check and inspect bounded Diagnostics in one focused sheet. Select a trigger,
choose Actions / Script handler, open a module and Link handler. Enter/exit,
once, cooldown, actor filters and ordinary action removal remain the trigger
controls. **Test Map** includes unsaved scripts. Each new test starts with fresh
script state. **Export complete project** includes scripts for every map. See [the API, limits and lifecycle](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/SCRIPTING.md)
and [the native stage 6 evidence](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.12.0.md#editor-0120-task6).

## Complete projects and source recovery (stage 7)

`Project/Export >` groups name/author/description, adding a level by name, switching
the selected level, using it as the entry, attaching a selected-level thumbnail,
and allowed transition destinations. The existing New Map/Open Map controls remain.
Metadata changes save current edits first. Level membership/manifest metadata
changes publish immediately; scene transitions use the ordinary level history.
There is no delete/rename-level command that could break authored references.

Use **Project → Level menu image** to choose or preview the selected level’s
image. Complete export keeps the original PNG at `thumbnails/<sha256>.png`.
For a new or updated official map, use a recognizable in-game shot from that
level. Import the exported file and check the image on its **Explore** card
before release. See the [image and release checks](INSTALLATION.md#0150-hosted-downloads).
Custom texture/model/sound importing remains unsupported and has no placeholder UI.

**Export complete project** takes an explicit `.placesmap` path. It saves edits,
then builds every project level and includes the editable sources. It uses the
same compiler and progress controls as Build Map, shares identical records by
hash, and publishes one archive. An existing destination must belong to this
project and remain unchanged through compilation. After a refused export, reopen
the export field to correct the same destination. Build Map compiles only the
selected level. A map with transitions needs complete Export for playback in the
player.

`Project/Export >` is available in an empty editor, so recovery needs no dummy project.
Recover editable project takes a project package and a **new** destination folder.
It validates the complete archive, every authored source, script and thumbnail,
then publishes the folder atomically without replacing any existing path. A
successful recovery opens the source project. A normal single-map compiled package
has no editable recovery payload and is refused with an explanation. The player’s
Import action installs compiled data for playing; it does not recover authoring files.

Check project and Migration check validate all declared version-1 source data and
bounded script initialization. Version 1 needs no conversion. Unsupported versions
are refused without writing; no legacy conversion is currently implemented.
A migration check never claims that it upgraded a file.

Allowed transitions is a comma-separated list of declared project level IDs for
this selected level. Trigger Actions / Change project level adds an ordinary
`change_level` action and declares its destination. Scripts may use
`api.change_level(id)` only for a destination in this list; `api.reset()` uses the
existing reset-to-start action. First navigation request per frame wins. Reset
cancels pending navigation. A transition loads only its destination, at its authored
spawn, with fresh VMs, world actions and player state; campaign progress persistence
is not implemented. See [project and package contracts](ARCHITECTURE.md#data-that-crosses-the-boundaries).

## Navigation inspection

Open `Navigation >` for the optional inspection panel. `Bake current source`
uses the production navigation compiler on the current document snapshot, without
building lighting or writing a package. Any source change, undo or level change
hides stale coverage and routes until another explicit bake.

Cycle through baked bodies or authored actors; the panel shows radius, height,
step limit and door capability. Coverage colors connected regions and marks
clearance/door refusals red. Use the height slice to inspect overlapping floors,
or show all floors. The displayed cell count makes the 12,000-cell overlay cap
visible. The underlying query still uses the complete baked graph.

`Start at agent` uses the selected actor or spawn point's authored position.
For a class-only entry, `Pick start` and `Pick goal` select floor cells
in the viewport. Green/pink endpoint markers and the route remain in the scene.
Feedback distinguishes invalid endpoints, disconnected/unreachable routes,
complete routes and budget-limited partial routes; it also reports expansions.
The inspection uses authored door state. Moving props and actor avoidance must
be verified in Play, where current physics and actor bodies are available.

### Readable native editor UI (0.12.0)

The scene's **Find** control filters object names/identities. Empty text restores
the full list. **Pose** stages a complete transform: edit several fields, Preview,
then Apply once. Preview does not mutate the document; Cancel restores the scene.
A refused Add clears selection so later transforms cannot edit an old object.
Prop Y is an offset above the first local floor; it does not imply upper-storey
ownership. Room cuts still remove both floor and ceiling.

**Configure → Capabilities** groups identity/interaction, typed state, events,
light circuits, physics details, AI/beam response and attached audio. Forms show
six rows with pagination. Events select the exact binding before editing its
conditions/actions or linking Luau; adding an exit event preserves the enter
event. Trigger identity and held policy are independent, and receipt can use
overlap, centre, or settled centre. Existing source extensions survive edits.
Instance/state renaming updates structured references and refuses maps with
Luau modules, whose dynamically constructed references cannot be safely guessed.

Physics details expose the reset group and independent standable dimensions.
**Use fitted catalog shape** installs an existing bounded fixed profile;
arbitrary hull/compound construction remains source tooling. The sound chooser's
**Listen** control plays one preloaded cue quietly for at most three seconds.
**Project → Map settings** exposes spawn, default materials, global presentation,
and fog. Existing `requires_full_lighting`, `hold_in_static` and
`static_switch` fields survive source round trips. Live circuits work on
all four lighting tiers.

The editor requests the native high-density drawable and uses an independent,
committed antialiased Roboto Mono atlas. Text/buttons scale uniformly with the
window; world texture quality does not affect UI text. The retained slate/mint
workspace groups project/distribution controls in Project, scene creation and
transforms in the left column, and build/view controls across the toolbar.
A mint outline identifies keyboard focus; numeric and script entry retain their
normal editing keys. Project → Map crosshair toggles the selected map's default
through normal undo/save history. Game `/crosshair help` documents overrides.

Project → Level menu image offers Choose PNG, Paste path, preview and Remove.
Use a 16:9 RGB/RGBA8 PNG up to 1280×720 and 4 MiB. The validated file is copied
under a content hash into `thumbnails/` and embedded unchanged in project export.
Per-map images appear before names in Explore maps. Only the entry map inherits
a package thumbnail; other maps use their own image or the neutral P fallback.
Removing an entry image also clears that package fallback, while leaving shared
PNG files intact. Browsing decodes only bounded visible images, not level worlds.

Entity Configure includes **Shadow only**, independent of **Solid** and AI.
It retains the posed model solely for real handheld-flashlight shadow casting;
Play hides the colour/reflection/emission mesh. Inspect preview keeps the authoring mesh selectable; Environment preview applies
the runtime policy. Spawn-point Configure applies the flag to its shared template.
Undo/save/reopen retain it. Use a supported animated model; unsupported or
character-budget-exceeded placements fail closed with a diagnostic. See the
[map and package contract](ARCHITECTURE.md#data-that-crosses-the-boundaries).


## Relay Annex authoring tools

`Geometry > Space and environment` groups complete-record forms for ramps,
stairs, guardrails, water, sky, snow/weather, directional sources, the selected
room ceiling, selected-floor overrides, explicit GLOBAL patches/regions and legacy actor routes. Select a room
before changing its ceiling or making an owned floor section. The form's record
number addresses its collection; previous/next and New choose records. Blank
optional scalar fields keep engine defaults. Vector components require numbers.
Preview validates the complete candidate; Apply enters one undo step. Escape or
Cancel restores the scene. Unchanged and unknown source fields remain intact.

Add Ramp opens a creation draft before validating the default pose. Enter its
complete destination and dimensions, then Preview/Apply. A bad default target
therefore cannot strand the author without transform controls. Staircases use the
longer footprint axis as the run; landings remain ordinary room sections. Rails
have explicit world base Y and optional rise, or follow the floor when omitted.

A selected-floor override splits only that room into owned rectangular sections,
keeps its ceiling plane and adds short boundary faces for an elevation change.
Other storeys retain their materials/elevations. Existing overlapping global
regions/patches, slopes and ambiguous same-plane carriers are refused explicitly;
use the GLOBAL forms to remove/rework those records first. Their warning explicitly
identifies the effect on every overlapping storey. This uses ordinary level geometry
and does not
change legacy global patch/region semantics. Water preview includes X/Z elevation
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

### Route and logic forms

Legacy route forms preserve ordered existing steps and offer Move, Wait and Pose
steps. Field labels identify step numbers; pages keep the sheet compact. The
validated path preview is sampled for display; admission retains the finer
collision/support check. Walking support follows the actor's current storey and
cannot silently fall to another floor. Navigation AI remains its separate system.

Safety includes exact dormant-item shape penetration candidates. Resting contact
within 2 mm is excluded; artistic placements receive no automatic movement.
Play's developer `/trigger show` also displays the nearest authored item's
actual shape centre and held/dormant/awake/sleeping state, plus nearby receiver
bands. Green means eligible occupancy under the real receipt/filter policy;
script conditions and completion remain separate. Ordinary gameplay warns after
a blocked release or sustained held-motion refusal. The overlay is opt-in.

Project/Export > Selected map title stores bounded `display_name` metadata. Inactive
menu rows read that metadata without loading inactive world semantics. Empty
titles retain stable-ID fallback. Guidance wraps authored paragraphs and splits
long words; Page Up/Page Down browse six-line pages; Enter/Escape retain dismissal.

Project/Export > Explore menu switches between **All maps** and **Entry only**. The
project-level setting saves scene edits first and publishes metadata atomically.
Entry only opens the declared entry map from Explore while retaining every
internal destination for transitions, direct diagnostic selection and import
conflict checks. Map settings, Allowed transitions, Map crosshair and Explore menu
have separate controls; the selected-level image remains in its dedicated sheet.

For explicit CPU latency checks, run `places-editor --debug profile PATH_TO_ISOLATED_PROJECT`.
It reports document operations and performs reversible in-memory transform/history
work. Native `--verify-script` recipes retain per-action handler and idle-wait
milliseconds in `timings.jsonl`. These commands measure editor work.
`places-editor --debug responsiveness PATH_TO_ISOLATED_PROJECT` additionally measures
cold/warm picker and thumbnail operations, safety scans, Inspect/Environment CPU
preparation and exact transform/history restoration against the real project.
It checks picker results against the uncached filter across themes, types and
queries. It opens no window, saves no source and writes no package. Preview
CPU time does not include GPU upload or input-to-present latency.

For native performance evidence, `places-editor PROJECT --performance-test`
requests Immediate presentation and removes the normal 16 ms loop delay. It
refuses a surface that cannot select Immediate; it does not alter saved player
settings or ordinary editor pacing. Set `PLACES_LOAD_TRACE` to a fresh JSONL
path for frame/pump intervals, successful presentation flags, actual mode,
physical drawable, focus and the SDL-reported display refresh rate. The same
opt-in logs split device/driver bootstrap and pipeline creation from project
preparation. Run outside compilation/capture work. Inspect steady successful
frames and verify display pacing before drawing FPS conclusions;
request-to-ready and action-handler milliseconds are latency measurements.

### Selection, structure and build review

Model/entity, fixture and material pickers show committed previews in a grid.
Type to search, Backspace or Cmd/Ctrl A to clear, cycle the theme button,
scroll or use Left/Right to page, and use Tab/Enter to select a tile and then
activate a separate asset action. Missing artwork is
labelled and does not disable a valid asset. Only visible artwork is decoded,
one tile per frame; at most 24 tiles are retained. Model previews use the shipped
GLB's bind pose, actual textures and tint; they do not continuously animate or
render the entire catalog.

**Project/Export → Check saved levels** runs the installed compiler in a
background worker. Verified packages can be reused. Rebuild a stale member
from its saved source. An integrity failure or missing output stays visible
with its cause. Both the project export
and individual outputs are considered, so an old individual file cannot hide a
valid project member. The panel pages through all levels and gives a cause per row. Select an individual row
to build that level. Verification output is bounded, each check has a 60-second
deadline, and cancel/close terminates and reaps the active verifier with an
eight-second maximum shutdown grace. Cancellation retains the last published
package. Entry-byte breakdowns are after ZIP decoding and before internal codecs; installed cache
and runtime RAM are separate and are not inferred from package size.

Drag the selected prop, light or isolated room's colored viewport axis. Toolbar
snapping applies, Escape/focus loss cancels, release commits one undo step, and
numeric controls remain. Isolated-room dragging carries supported contained
records, explicit spawn heights and elevators owned by that room or its sole
landing hall. Local landing heights and incoming same-map links follow together;
destination identities remain stable. Shared elevator shafts, shared/stacked room
boundaries and coordinate-bearing global terrain/scripts
receive a refusal requiring explicit numeric/group review. It does not guess
which neighboring authored room should move.

For stairs and floor clearance, see the structural backing section of the map
authoring guide. Connect two floors previews the shaft cut and landings before
applying ordinary editable records. Cancel leaves source unchanged.


## Simple and Advanced authoring

The editor starts in **Simple**. `Mode` switches instantly to the existing
Advanced inspector and back; both operate on the same document, selection,
source buffers and undo history. Mode switching never converts level data.
Horizontal footprints are labelled Room1, Room2, etc.; Floor denotes a
vertical storey. Physical walking areas use Surface in controls and prompts. Display labels do not rename stable object or level references.

`New Room` opens a six-field form for position, size, floor height and ceiling
height. Its default footprint starts east of the selected room on the same
storey. Preview does not modify the document. Apply creates one history step;
Cancel restores the source view. A room supplies floor and ceiling; walls,
openings, doors and stairs are explicit geometry choices. `Move / exact size`,
`Choose model`, `Rooms / stairs` and `Events / scripts` expose focused workflows.
The existing actual-asset thumbnail browser, themes and numerical controls
remain available in both modes.

Select a room and drag a yellow edge handle to move that edge while keeping the
opposite edge fixed. The toolbar controls snapping; live dimensions show metres.
Release commits one undo step; Escape or loss of window focus cancels. Shape also
provides West/East/North/South numerical displacement fields. Connected outer
edges can expand; moving a shared boundary or overlapping another room is refused.
Perimeter wall slabs and their doors, wall fixtures and surface decals move in
one transaction. Side-wall openings keep their world positions. Unsupported
shrinks, cut openings, spanning walls and uncertain elevated fixed-prop attachments
are refused for explicit review. Ordinary content remains in world coordinates;
this is not a freeform wall topology solver. Axis handles provide translation
alongside precise controls for other supported scene objects.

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
preserves the ordinary serialized AI component and Luau contracts. This phase
adds no package or source-format compatibility layer. Prepared data contracts
remain unchanged. The broad compiler source fingerprint includes renderer/debug
files, so this phase changes the compiler freshness stamp even though it does
not require a package-format migration.

## Light flicker

In either mode, select a ceiling or wall fixture and choose **Light flicker**
(also available in **Configure**). The effect button switches between two
independent forms; Apply changes only the displayed effect. Closing keeps pending
fields. Reload explicitly discards them. Applied changes use ordinary undo/redo,
Save, project export/import and Build Map.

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

**Glow only** animates the face/material emission with frequency, drop depth and
phase, using the existing `animated_emissions` flicker effect. It does not change
room illumination. Its asset ID explicitly applies to **all matching fixtures or
material surfaces in the level**, including other instances of the selected
fixture. Depth 0.6 can lower the face glow to 40% of its authored value. Off removes
that asset's animation entry. Applying Flicker replaces an existing Pulse entry
for that same asset; other assets and actual-illumination controllers are retained.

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


## Pillars and automatic trim (0.13.1)

Open **Customize > Geometry / stairs** and choose **Rectangular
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

The small native validation source is
[`editor_trim_contacts.json`](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/tests/fixtures/levels/editor_trim_contacts.json).
It includes bare and trimmed wall-floor contacts, both pillar shapes, all four
band choices, a straight wall entering a circular pillar, and an angled arc
junction. Production maps are not inputs to ordinary tests.

## Review a wall-alignment plan

Run the read-only native planner against the saved level:

```sh
places --repair-geometry --level path/to/level.json --plan plan.json
python3 src/map_compiler/geometry_check/repair_alignment.py --plan plan.json --check
```

Review the proposed wall, baseboard and floor edits. Apply them manually in the
native editor, validate and save there, then run the planner again. Neither
command applies edits to a level source.

## Construction generators (0.13.1)

**Customize > Geometry / stairs** opens the same geometry menu in both modes. Select a carrier wall for **Wall recess / niche** or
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

When changing a wall, opening or room, keep the whole rectangular cut
inside the wall and under the roof across its width. The same fit check
runs while dragging a room edge and when changing the roof. Lower the sill, reduce
the size or raise the ceiling if the editor reports a missing or partial cut.
Older projects can still open for correction. An unrelated edit leaves
existing glass and any physical blocker at their saved dimensions.

The existing light **Mount Surface** command fits the actual niche backing.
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

To build by measurement, open **Customize > Geometry / stairs > Edit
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

Choose **Lighting → Circuits / preview**. The checked fixture list
supports one or several lights; **Paint** lets viewport clicks add/remove fixtures,
then **Circuits / preview** returns to the assignment sheet. Opening a linked fixture
or its switch selects that circuit's members. Choose a fixed prop in the right
column, or **New switch** to add the existing wall-switch asset at the view centre.
**Assign switch** links the checked fixtures in one undo step. Move the switch
to its desired mount afterward. No source IDs or script authoring are required.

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
ownership refusals. **Preview off/on** changes only the preview. Use
**Test Map** to exercise the game events.

A compatible power, colour or intensity edit can reuse the installed
geometry. Other edits prepare an updated scene on the preview worker.
A newer edit, cancellation or undo invalidates older results. Previewing a
change leaves the saved files and published packages alone.

### Utility props and HVAC (0.13.1)

Props / scene objects > Static prop (catalog) creates a passive prop; Configure
opens its model picker. The Backrooms utility kit includes six HVAC modules.
Select one for **Customize > Duct joins**, or Duct in the precision inspector.
Choose a source end and direction or target, preview the framed result, then
Apply one reversible pose. Green A/pink B guides mark outward end normals.
Joins require matching scale and preserve rectangular aperture orientation.
Use Pose for free pitch/roll and height; these small ducts are decorative,
separate from crouch tunnels.

Five operational fluorescent variants appear in Add Light and use the existing
Mount and Circuits workflow. Passive prop versions and static utility
doors are labeled explicitly. The editor viewport is silent; Play owns local
HVAC playback. See the [kit guide](../assets/references/backrooms/phase6/INTEGRATION.md)
and its non-release showcase for placement, collision and source conventions.

### Reuse tools: room prefabs, room styles and prop variation (0.13.1)

**Reuse tools** is visible over the viewport in Simple and Advanced modes. Select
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

Capture includes the room and local tunnels, contained walls with openings,
recesses, surrounds and trim, rectangular/circular pillars, fixed furnishings,
interactive doors and ceiling/wall fixtures. It retains real catalog assets and
self-contained native circuits; each stamp receives its own entity and circuit
identities. Unsupported global geometry/gameplay content, partial carriers,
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

## Contextual surface details (issue #33, 0.13.1)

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
Safety locates older placements that span a ceiling step. Move, turn or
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

Each level defaults to Gameplay saves: Off in Project. Add to scene > Checkpoint
volume creates a named amber trigger; ordinary selection/transform, Events/actions,
undo/save/reopen apply. Persistent checkpoint playback requires a final exported project in the player. See [the supported persistence contract](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/CHECKPOINTS.md).

## Spawn and test here

The **Play Here** button beside Test Map is available in both control modes.
Choose **From camera** (Cmd/Ctrl Shift P) to retain the editor camera's actual
eye, yaw and clamped pitch. The camera must have standing clearance and be
within one walking step of standing height above a real floor. Choose
**Choose a floor** and click a visible floor to stand there with the same view
direction. Esc cancels the picker. Walls, doors, fixtures and props block floor
picks; points in voids or without standing clearance report a reason.

The temporary pose lasts for one [Quick Test](#quick-test). Press **Esc**
to return to your edits. **Test Map** still starts at the authored spawn.

The **Build > Elevator** placement tool fits a doorway to the actual wall face
and automatically chooses its facing direction. The preview and click share
that fitted pose, including off-grid wall positions. It creates/fits the host
opening in the same undoable edit and refuses insufficient room gaps, occupied
openings, thick host walls and cabin/ceiling intersections with an explanation.

The keyboard-accessible **Tools > Geometry / stairs > Space / environment >
Elevator: enter coordinates** creates a first cabin through the existing numeric
form. Enter its ID, door-centre X/Z and yaw; **Destinations >** edits each landing's
world Y, label and optional project-level/arrival reference. The initial two-stop
vertical default is unchanged: for a single cabin, visit destination 2 and remove
it before Preview. The initial local landing must remain. Numeric entry uses the
exact authored pose and needs a clear shaft and matching hall opening; it does
not perform pointer host fitting. **Build > Elevator** retains that fitting tool.
Preview/Apply/Undo operate on complete `elevators[]` records;
`<`/`>` select existing records. The second page edits the stop list. Embedded
testing supports local rides, doors and positional cues. To check cross-level
destinations, **Export complete project** and import it in the player. See [Elevators](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/ELEVATORS.md).


### Elevators embedded in pillars

**Build > Elevator** fits its entry to the selected wall or pillar automatically.
Wall depth alone does not reject placement. A sufficiently large rectangular
column or circular pillar is hollowed for the actual cabin and sliding pockets;
a smaller pillar or a gap that intrudes into an adjacent room is refused with
**Not enough space**. Circular hosts receive a flat fitted entrance and a curved
shell. The edit saves ordinary architectural pieces and the elevator together;
one Undo restores the original solid host. Existing links and other rooms are
preserved. See [dimensions and clearance](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/ELEVATORS.md#space-and-artwork).

## Advanced live cinematics

**Advanced / All tools > Cinematics** edits ordered camera and existing Script
rows on ordinary sequences, using a normal player Trigger or selected interactable
prop as controller. Prop interaction retries after close and spends Once only on
success. Preview validates without mutation; Cancel discards the draft. Capture
start/end views, choose a completion destination and Apply as one undoable edit.
Use **Test Map** for camera and NPC behavior. To check a level change, use
**Export complete project** and import it in the player.
See [Live in-engine cinematics](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/CINEMATICS.md) for camera fields, busy/once policy,
interruption behavior and the source contract.

### Single and paired hollow-metal exit doors

In the Doors browser, choose **Hollow-metal exit door** or **Hollow-metal exit
door pair** and select **Place**. This creates a complete compound prop at the
view target. You can also choose either model in Props and use **Place**.
Select its prop entry for position/yaw/uniform scale, fit the specified actual
wall opening and use Test. Existing slab style choices remain unchanged.
Active-mechanism model replacement is refused to preserve authored wiring.
See [exact placement, behavior and source contract](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/EXIT_DOORS.md).


### Numeric walls and native creature drafts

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

### Numeric stair shafts and fixtures

Tools > Geometry / stairs > Space / environment > Stair shaft / numeric cut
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
uses its catalog ID. Blank Power/Range retain legacy defaults. Page exposes yaw
and alignment. Space / environment > Light / numeric placement edits existing
records using < / > or creates another with New. Pointer placement is retained.

### Player health rules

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

Health rules are currently selected per map. Reusable Game Modes, rule-set
import/export and scripted modifiers are not implemented by these controls.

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

### Player tool inventory

Open **Project/Export > Game Modes > Crowbar**, then enable **Give player crowbar**.
It is off by default for new and old maps. Set damage in whole HP, reach in
metres and swing speed in swings per second (including recovery). Allowed ranges
are damage 1–65535, reach 0.1–4 m, speed 0.25–5/s. Changes use ordinary undo/redo
and save/reopen. Granting a tool does not enable the separate health rules.

In **Test**, `1` holsters/redraws the crowbar and one left click starts one swing.
A carried physics prop is safely dropped first on that same click; with the
tool holstered, left click keeps its normal throw behavior. Holding a button
does not repeat attacks, and clicks during recovery are not queued. The small
first-person hand/forearm uses the player's saved colour. Stopping or restarting
a test discards its temporary inventory/swing state. NPC death reaction policy
is separate from the HP changes; this step adds no automatic NPC defeat behavior.


## Game Modes (0.14.0 foundation)

Open **Tools > Project / export > Game Modes**. This section edits the selected
map, using its normal undo/redo and Save controls. Opening it never turns on
health or changes an old map.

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
6. **Save** writes the map and its independent mode copy into the project folder.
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
