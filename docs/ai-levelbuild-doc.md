# Building a Places map with an agent

Give the agent this file and a brief for Places 0.15.0 pre-alpha.

> Read `docs/ai-levelbuild-doc.md`. In a new 0.15.0 project called Night Library,
> make a warm reading room and a cooler hall beyond a working door. Let me turn
> off the reading lamp. Use installed assets. Walk the route both ways, then
> deliver the editable project and a playable export in my chosen folder.

## Start with the route

1. Identify the entrance, the first thing the player should notice, the action
   or destination, and a way back. Decide which spaces share one continuous
   world. Ask when an unspecified choice changes the requested gameplay,
   destination, ownership or permission to replace existing work.
2. Check the current build, applicable repository instructions and
   [asset catalog](../assets/catalog.json). For development checks, use a
   new 0.15.0 project. Group related checks in a single multi-level project
   when useful. Open an existing map only when the user identifies it for
   this task. Leave private prototypes, open sessions and their locks alone.
3. **Author only through the native editor.** Use its controls to create,
   change, validate, save and export. Never write or patch level JSON,
   project manifests, modes or packages, generate maps with code, or use
   scripts to bypass editor validation. If a requested operation is missing,
   describe the exact limitation and the closest supported design. Get
   agreement before changing an essential part of the brief.

## Open the right document

Choose **Build/Edit Levels** in Places. Use **New Map**, type a name, read
the ID and select **Choose parent folder**. The editor creates a folder
named for that ID. Use **Open Map → Project folder** to reopen it. Choose
**Project/Export → Levels** to switch members. Check the title, active level
and unsaved state before making a change. If given only a complete export,
use **Recover editable project** into a new folder. Saving a temporary
package session can update the opened archive.

A direct desktop launch also opens the real editor. On Mac its executable
is `Places.app/Contents/MacOS/places-editor`. On Windows it is
`places-editor.exe` beside `places.exe`. In a built checkout use the matching
binary under `target/release`. These are alternative launches, with example
paths to replace.

```sh
places-editor --new "/absolute/new/Project"
places-editor "/absolute/existing/Project" --level entry
```

Use `--level` with an existing member ID. Let the package discover its bundled
assets. For a development binary outside the package, use `--asset-root`
with the absolute path to the matching `assets` directory. Keep scratch runs
in separate absolute `PLACES_STATE_ROOT`, `PLACES_CONFIG_ROOT` and
`PLACES_CACHE_ROOT` directories.

## Work in short, visible edits

- **Basic** has room, wall, opening, door, surface, prop, light, stairs and
  player-start tools. Click **Basic** or press Cmd/Ctrl Shift M to switch
  to **Advanced** for precise fields, finishes, generators, behavior and links.
  Both views share the same document and history. **Tools** (Cmd/Ctrl K)
  searches commands. Tab and Shift Tab move focus. Enter activates a control.
- Left-click geometry or choose a **Scene** row. Check the selection label,
  storey and bounds. Use **Layers** to inspect overlaps. Respect locks and
  restore deliberately hidden or isolated layers before final inspection.
  Right-drag orbits, middle-drag pans, the wheel zooms and F frames. Hold
  the right mouse button with WASD and Q/E to fly and change height.
- Work in metres on X/Z with Y up. **Grid**, **Snap** and **Step** are
  separate. The grid is one metre. Arrows nudge horizontally, Page Up/Down
  vertically and R rotates where supported. Check local versus world Y.
  For a number, select the value, clear with Cmd/Ctrl A, type and press Enter.
- Use **Exact transform** or a specialist form for related changes.
  **Preview** shows a proposal. Inspect it from above and from inside.
  **Apply** accepts it. Esc cancels the active draft or pick. Some tools
  commit on a click or Enter. Check status and selection before clicking
  again. Cmd/Ctrl Z undoes, Shift Z with the same modifier redoes. Use
  **Save Map** (Cmd/Ctrl S) after a coherent edit and before changing levels.

### Driving the native controls

When supported, `places-editor "/absolute/Project" --verify-script "/absolute/input.json"`
runs the desktop editor with bounded UI input. Use short, disposable input
files outside the project. The following is an inspection request for a saved
project. Supply a fresh absolute output path.

```json
{
  "output": "/absolute/scratch/inspection",
  "actions": [
    {"action":{"kind":"wait_idle"}},
    {"action":{"kind":"checkpoint","name":"scene"}},
    {"action":{"kind":"control","action":"project.open"}},
    {"action":{"kind":"checkpoint","name":"project"}},
    {"action":{"kind":"close"}}
  ]
}
```

Read `visible_controls` for each command, ID, target, units, current value,
enabled state and reason. Use a unique visible command or the region-qualified
ID with its target. Copy `project`, `member`, `selection` and `revision` from
the live `context` when guarding an edit. Use `context.draft.key` as `draft`
when present. Reacquire them after changing a record, selection or level.
Never guess handles from array indices or reuse stale coordinates.

Common paths include `scene.search` → `scene.select`, `catalog.search` →
`catalog.choose` → `catalog.place` or `catalog.apply`, and `author.open` →
`author.section` → `author.edit` → `author.field` → `author.preview` →
`author.apply`. Follow the visible controls at each step. `world_pointer`
and `world_click` project a visible `[X, Y, Z]` point through normal picking.
A wall can intercept it. Read `diagnostics`, `focused_target` and status on
refusal. Wait for preparation with `wait_idle` and a running Test Map with
`wait_test`. Use `capture` when a spatial result needs a picture. Handle
native file dialogs interactively. See [control addressing](EDITOR.md#addressing-a-visible-control).

## Build a walkable shell

Find the specialist forms below in **Tools → Environment / space**. Tool
search also has shorter names. For example, **Shaft** opens **Stair shaft /
numeric cut** and **Ceiling / room sound** opens **Room ceiling / acoustics**.

- **Build → Room** starts a draft. The starter already has a 6 × 6 m floor,
  four joined walls, a ceiling, one light and a player start. Use **Room /
  size and elevation** and **Room ceiling / acoustics** to set the envelope.
  Match adjoining floor heights unless you intend a step. For open footprints
  use **Select rooms → Add perimeter walls** once. Check shared edges for
  double walls, gaps and low ceiling edges.
- **Wall** uses two floor clicks. Preview the second point, then click to
  commit. Hold Shift for free placement. Drag the endpoint handles, or use
  **New wall by endpoints / angle** for exact diagonals. Wall headings run
  from +X at 0° to +Z at 90°. Use **Reverse wall** to reverse the run while
  preserving physical finishes. Keep openings on axis-aligned sections.
  **Curved wall** takes a centre, radius, thickness, start and signed sweep.
  Inspect both ends, inside and outside, in preview and at eye height.
- On a shared wall, **Opening** cuts a passage. **Door** fits a working leaf
  and can cut its opening. Check swing clearance, both approaches and the
  return route. For a window use **Glazed window / storefront lite**.
- Select the actual face. Use **Surface** or **Assets → Surface**, choose
  the target floor, ceiling or wall face and search by catalog name. Choose
  a tile, then **Apply**. Check texture scale, shine and trim continuity.
  **Selected room override** confines a floor change to that room.
  **GLOBAL surface patch** and **GLOBAL surface region** can affect every
  overlapping storey.
- For stacked rooms, **Stair shaft / numeric cut** opens the planes. Add
  the flight separately using **Stairs** or **Staircase**. The longer axis
  is the run. Check **Ascend to minimum X/Z**, foot elevation and rise.
  Give each end a supported landing. Use **Ramp**, **Suspended deck** and
  **Railing / fence path** where appropriate. Leave gaps at entries. Test
  both directions for headroom, edge falls and collisions.
- **Build → Elevator** fits a cabin and opening to a clear wall. Select the
  first cabin, choose **Link** and click the second. In **Tools → Elevator links →
  Destinations** check landing heights and labels. Create the receiving lift
  before targeting another level. Test boarding, riding and leaving.

## Fit objects and shape the atmosphere

Use installed catalog IDs and inspect `asset_type`, theme, size, solidity
and description. Search **Assets → Props**, choose a tile, **Place**, hover
a visible floor and click. Use **Replace** for a selected prop. **Physics**
is for movable objects and their pickup rules. Keep clear paths around
furniture, handles, switches, moving doors and spawn points.

With **Snap** on, place a ceiling fixture from **Lighting → Place** by
clicking the floor below it. Aim a wall fixture at solid wall. Check the
correct storey, face, height and housing. For precise placement use
**Tools → Fixture details / light settings** and check world Y. A prop's Y
is relative to the room floor. After changing pose or scale, choose
**Mount to surface** and preview **Floor**, **Ceiling**, **Near wall face**
or **Far wall face** as offered. Apply only when the measured back or feet
meet the support. The small 2 mm clearance is deliberate. Inspect from the
side and underneath. Move away from holes, slopes or steps when refused.
Manual adjustments stay put, so correct floating or buried objects explicitly.

**Pool exits need two decisions.** The solid `core:pool_ladder` prop has
feet on the basin floor and rails curving over the deck. Check its transformed
bounds against the basin depth and orient the curves toward the deck. For
climbing add **Ladder / climb volume** on the accessible side, clear of
solid mesh. Set minimum X/Z, width, depth and bottom/top world Y at the
player's foot heights. Face toward the landing (0° toward −Z, 90° toward
+X). Keep the approach and deck exit open. **Water volume** is separate.
In **Test Map**, swim in and hold movement toward the deck to climb. Walk
clear at the top. If this cannot work, agree on a different exit design.

- Switch **Neutral inspection** to **Authored lighting**. Light the route
  first. Use a warmer pool around a destination or cooler fill for an
  adjoining space. Balance power, range and colour with surface reflectance.
  Check shadows, glare, dark corners and spill through closed walls.
  Face emission and room illumination are separate. Lighting is real time.
  Never run a CPU lighting bake.
- **Lighting → Circuits / preview** lets you check fixtures, select a fixed
  prop or **New switch**, then **Assign switch**. Try **Preview off** and
  restore the circuit. Verify the switch in play. Use **Sky**, **Directional
  light**, **Regional fog** and **Snow / weather** only where they serve
  the scene. Keep signs and exits readable.
- In **Room ceiling / acoustics**, set **Room ambience**, **Music**,
  reflections and decay. Try `quiet_air` and music **Off** for a quiet room.
  **Acoustic material** changes absorption and transmission. Match **Water
  sounds** across adjoining basins. Use **Props / sounds / signs** for
  emitters. **Listen**, set gain, range, **Positional**, loop and start
  behavior, then check the transition through a doorway.

## Make the space work

1. **Build → Player Start → Pick floor in scene** places the saved start.
   Use **Face camera direction** or enter X, Z and facing. Keep standing
   clearance above supported ground. If a wall or prop intercepts the pick,
   change the view or enter coordinates. Check the first view for a clear
   route and a recognizable landmark.
2. Use **Props / sounds / signs**, **Object settings** and **Events and
   actions** for interactables, entities and triggers. **Logic nodes**
   supports gates, timers, counters, latches and resets. In **Wiring /
   linked exits** choose **New**, the source, event, action and target.
   Check whether it should fire once. Use **Scripts / Luau** inside the
   editor only when needed. For actors, set the spawn, then **Actor route /
   ordered steps**. Check the actual actor's clearance.
   For a delayed entrance, clear **Start active** on a placed character
   and use **Activate or deactivate actors**. For repeated spawns, author
   the route on a spawn point without AI, give each spawn a name and use
   **Control spawned actor route**. **Reset selected owners** takes IDs
   separated by `|`. Include the actors, timers and event owners that
   should rewind and leave persistent switches out. Reset any local Luau
   clock in the same handler. Check a second cycle in Test Map, including
   waits, contacts and the switch state. See the [editor steps](EDITOR.md#actor-lifetimes-and-encounter-scopes)
   and [Luau examples](EDITOR.md#scripted-encounters).
3. Leave a walking tour simple. **Game modes / Zombie Horde** covers
   movement, health, equipment and Horde rules. For **Prop Hunt / teams
   and disguises**, place stationary props first. Enable the mode, set
   timers, select eligible **Disguises**, add both **Team starts** and
   run **Check setup**. Keep Horde, health, weapons, encounters, gameplay
   saves and outgoing travel off. Verify rounds in the actual multiplayer
   game. A solo walkthrough checks only the space.
4. For separate levels, **Project/Export → Add level** creates a member.
   Choose **Use selected as entry** on the intended first level. For simple
   travel use **Change project level** and review **Allowed transitions**.
   For specific arrivals, save **Arrival markers** in the destination first.
   In the departure level wire `enter_volume` to `exit` with the destination
   ID and marker. Carry only matching latch IDs. Author the return trip
   explicitly. [Linked exits](EDITOR.md#logic-and-linked-exits) describes
   state transfer.

## Check, play and hand over

1. Run **Safety check**. Inspect highlighted geometry, drops, overlaps and
   unsupported objects. Preview any proposed fix. In **Navigation inspection**
   choose **Prepare navigation**, the body and height slice, then **Pick
   start** and **Pick goal**. For an actor use **Start at agent**. A partial
   route does not prove reachability. Check door state, widths, steps and
   headroom. Prepare again after edits if the data is stale.
2. **Test Map** (Cmd/Ctrl P) starts from the authored pose with unsaved edits.
   Move with WASD, look with the mouse, press E to interact and F2 for logic.
   Walk the critical path and back. Try the required actions. Esc returns to
   editing. Use **Play Here** for a local fix without moving the saved spawn.
   Fix the owning object or link, then repeat only the affected check.
3. **Save Map**, then **Check**. Read the named level, object, field and
   reason. Reopen the owning form for errors. If the source changed on disk
   or a different session holds the project, stop and reconcile ownership.
   Never remove a lock or overwrite a newer export to silence a refusal.
4. **Build Map** prepares one playable level. Use **Project/Export → Show
   folder** to locate the file. **Export complete project** creates one
   `.placesmap` containing all members and editable sources. Use it for
   linked levels. Wait for success. A previous file can survive cancellation
   or failure. Keep the whole editable project directory.
5. Use **Play export** or open Places and choose **Explore → Import file**.
   Select the finished file and open its card. Confirm the saved spawn,
   lighting and the requested route, including linked travel in the game.
   Report the project and export paths, build version, what you actually
   played and any remaining warning or unverified multiplayer behavior.

### Optional inspection of saved work

Use the integrated compiler only on an unchanged editor-saved project and
its output. Replace the paths and member ID. Choose the matching verification
command for the export type.

```sh
places-editor compile check-project "/path/Project"
places-editor compile validate "/path/Export.placesmap"
places-editor compile inspect "/path/Export.placesmap"
places-editor compile verify "/path/Project" --level entry --package "/path/Level.placesmap" --require-current
places-editor compile verify-project "/path/Project" --package "/path/Export.placesmap" --require-current
```

Use [compiler help](MAP_COMPILER.md#command-line-contract) for diagnostics.
Rebuild stale output through the editor. If the native editor, a required
asset or a requested capability is unavailable, report the blocked step and
preserve the last good project.
