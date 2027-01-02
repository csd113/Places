# Game

The game is the playable application. It turns the engine's scene and package
data into a visit: player movement, menus, input, sound, checkpoints, local
multiplayer and the frame loop. The editor and Map Compiler can build a package
without ever starting this application; the game's job begins when someone
launches `places`.

After [building and importing Reading Room](ARCHITECTURE.md#one-walk-through-the-whole-system),
choose it in **Explore**. The game asks the engine
loader for its `.placesmap`, waits while the world is decoded and uploaded,
places the player at the authored spawn, and starts the ordinary simulation.
From that point the game owns the camera, input, pause menu and session state,
while the engine owns the scene, collision, entities and drawing.

## Starting up

[`game::run`](../src/game/mod.rs) resolves installation and user paths, loads
`settings.json`, creates the window and renderer, and starts the application
loop in [`src/game/app/`](../src/game/app/). The menu loads no world.
The [previous editable menu project](../maps/archive/projects/menu.zip)
remains archived.

The [menu background](../src/game/ui/menu_background.rs) decodes a matching
poster and a silent eight-second WebP loop from
[`assets/shared/frontend/`](../assets/shared/frontend/). Controls accept
input while the poster loads. The movie starts when frames are available,
using three reusable buffers. A slow start, stall or decode error leaves
the poster in place or restores it. If neither image can be read, the
controls remain usable against a plain background.

The effective graphics preset determines playback independently of the
lighting tier. Low loads the poster alone. Switching to Low retires the
current movie and discards pending uploads. Raising quality starts a fresh
decoder asynchronously. Entering a map or leaving for the editor releases
the menu media.

The game does not compile level JSON. It discovers packages through the engine
[`LevelManager`](../src/engine/loader/manager.rs), imports a package when asked,
and loads an already prepared world. Explore stays empty until a package is
available. Re-export older projects through the editor before importing them.

**Build/Edit Levels** resolves the editor beside the running game. An unavailable
executable leaves the menu open. A valid request stops the frame loop once,
joins workers and releases the window, audio and renderer. The game passes its
path and asset root as separate arguments and exits when the editor signals
readiness. If startup fails or takes longer than a minute, the game retires
the failed process and restores the menu at the current quality setting
with an error. It skips the startup map request. When the editor launched
this player through **Play export**, choosing **Build/Edit Levels** returns
to the original editor and its open document.

**Credits** sits above **Back** at the bottom of **Settings**. Dismissing it
returns to the same Settings screen. License notices accompany the installation.

## Choosing and loading a place

Explore lists installed menu entries. The [catalog worker](../src/game/app/map_import.rs)
refreshes the list and reads descriptions and visible thumbnails off the
input thread. Sibling cards share a checked package reader. The frame loop
discards stale results when the request or file identity changes. A selection
during refresh waits for the matching entry in the new list.

Starting a place issues a separate load request. The
loader runs on a worker while the game keeps its event loop responsive. The
game waits for CPU preparation and GPU installation, then commits the world.
The [load commit](../src/game/app/load_commit.rs) runs `install_loaded_world`.

For a disk load, [`prepare_world`](../src/game/app/loading.rs) admits the
selected member and installed catalog once per request. On a cache miss,
material resolution and the [prepared record reader](ENGINE.md#prepared-package-records)
borrow those inputs in parallel. The worker moves the level into the
loaded world after both finish. Canonical props and material overrides use
the same checked inputs. For Explore, the worker probes the admitted
checkpoint identity first. Without a prompt, the same preparation continues
through both branches. A prompt releases the reader. Choosing Resume or
Start new rechecks the installation, revision and checkpoint selection.

A prepared cache hit still checks the level, catalog and dependencies.
Reuse requires the same manifest and Unix file identity, including change
time. Windows checks the open file ID and decodes the requested records
again. Replacing the file at the same path invalidates an in-flight load.
On Unix the cache can retain unrelated revisions within three entries and
192 MiB. A weak reference can find larger records still owned by the
displayed world. When the unchanged build, material coverage and owner order
permit, a visit without cargo can also reuse immutable transport and
occluders. Each visit owns its physics, scripts, actors and visibility state.

The worker keeps each fixed light controller's original prop ID and slot
with the decoded records. [Elevator cargo](../src/game/app/elevator_cargo.rs)
can leave a member or return at the end of its prop list. After placing the
passengers the worker checks the ordered controller IDs. If a prop slot
moved, it adjusts the draw metadata for this visit before preparing rays
and installing the scene. Fixture slots stay first. Meshes, vertex and
index data and images stay shared. A graphics refresh keeps the running
entity order and updates passenger poses in place. It maps the stored
slots to that order even after a cache miss. A refresh keeps the
player's live position and skips arrival checks at the map spawn.

When the last passenger using a character model leaves, the worker
suppresses its non-casting static pose for that visit. After a model
reload, playback and surface marks follow the same actor only if its
model path and complete decoded model still match. A physical passenger
starts at its resolved entity transform. The installed floor and barriers
then govern movement.

Before [GPU installation](ENGINE.md#prepared-world-installation), the game
applies checkpoint, passenger and host-owned shared state to the private
candidate. The [item runtime](../src/game/app/item_runtime.rs) reads each
movable prop and barricade board's final pose from its physical body.
The displayed level, audio, held items and checkpoint binding stay live
while the renderer stages those draws. The host checks for peer changes
again before commit. On acceptance the game binds the matching bodies
without respawning their visuals, applies the new map policy and publishes
readiness. Linked travel uses the same commit path.

Loading is cancellable. A failed load keeps the previous world or returns to the
menu with a bounded error; it does not leave a half-installed session running.

### Saving and resuming

The [checkpoint record](../src/game/persistence/checkpoint.rs) combines a
[session player snapshot](../src/game/session/spawn.rs) with world state and
the [travel ledger](../src/game/travel/cargo.rs). The ledger records elevator
cargo and resident poses. The [live adapter](../src/game/app/elevator_cargo.rs)
reads and installs physical items. The session handles movement within one
member, while [cross-member travel](../src/game/travel/elevator.rs) coordinates
the handoff to a new world.

The [checkpoint controller](../src/game/app/checkpoints.rs) takes a snapshot
after simulation events settle. The [writer](../src/game/persistence/campaign/writer.rs)
orders checkpoints and campaign receipts together, with at most four
outstanding requests including uncollected replies. A full queue refuses
a checkpoint visibly. Dirty campaign progress stays with its installation
until acknowledged, even across travel.

Before publication the writer takes the stable receipt lock, checks the
collection generation and pins the selected checkpoint package. It tests
entity restoration, validates the previous save before retaining a recovery
copy and checks the named file again at replacement. Both save types sync
the temporary file, replace the destination atomically and sync the parent
directory. A failed final sync reports uncertain durability. Only a confirmed
reset clears live progress. Later completions remain pending. Resume waits
for outstanding writes, rechecks the checksum under the receipt lock and
restores a candidate world before committing. Shutdown pumps events while
the writer drains.

For native attribution, set `PLACES_BENCH=1`, `PLACES_BENCH_WORK=1` and
`PLACES_VERBOSE=1`. Each work entry records calls, units and elapsed
nanoseconds on its reporting thread. Nested and concurrent spans overlap.
Use a fresh `PLACES_LOAD_TRACE` file to correlate request generations,
worker activity, upload, successful presentation and accepted input.
Ordinary journal events keep compact context. Full state snapshots require
an explicit trace.

### Named arrivals

A linked exit resolves a declared destination in the same complete project.
An ordinary map link uses the destination spawn. For a named arrival the
game [prepares a candidate world](../src/game/app/elevator_runtime.rs),
resolves the marker against the floor, checks player clearance and adopts
the marker's facing. Every selected flag must name a latch in both maps.
The receiving latch outputs run through the destination's event bindings.
An empty selection carries no flags. Loose items and inventory stay behind.

An unavailable member or invalid marker leaves the current level playable.
The message identifies the missing map or marker. A load failure during
travel releases the pending arrival before another request can start.

## The play loop

The [game tree](REFACTOR_TREE.md#game) separates the playable session from
the desktop loop. The desktop [`FrameLoop`](../src/game/app/mod.rs) coordinates
[events](../src/game/app/events.rs), [commands](../src/game/app/commands.rs),
[menus](../src/game/app/menu.rs), [window changes](../src/game/app/window.rs),
[presentation](../src/game/app/present.rs) and [diagnostics](../src/game/app/diagnostics.rs).
[Editor Test Map](../src/editor/playtest/session.rs) drives the same
[`Game`](../src/game/session/mod.rs) and [`CollisionWorld`](../src/game/session/world.rs)
without starting the desktop loop.

[Movement](../src/game/session/movement.rs) owns stance and the fixed step.
Its [helpers](../src/game/session/movement/) resolve horizontal and vertical
motion, floor support, ladders and water. Both drivers use shared
[carry placement](../src/game/session/carry.rs), [player models](../src/game/session/player_model.rs)
and [flashlight behavior](../src/game/session/flashlight.rs).

The frame loop reads input, advances the player and entities, updates audio and
presentation, and draws the scene and UI. The engine supplies collision,
navigation, entity commands, camera math and rendering; the game supplies the
player controller, interaction rules, menus, checkpoints, console and session
policy.

The game and Test Map consume actor membership changes from the
[entity world](ENGINE.md#actor-lifecycle-and-route-ownership). They retire
any live ragdoll before removing or rebuilding the character. A scoped
reset keeps the player's location, camera and unrelated interactions.
Reset to Start still restores the player and reloads the scripts.

The [world label layout](../src/game/ui/world_labels.rs) projects visible
interaction names onto the same viewport as the camera. A name that
would cover another keeps its horizontal anchor and moves up to clear
the other plate. If the upper edge leaves too little room, the layout
tries below the anchor. It omits a name only when neither side fits.
The interaction prompt and targeting still use the original world point.

The controller tests step clearance against real treads and follows the
walking pitch when grounded. Point queries include shared endpoints. Hull
support needs positive area on the carrier. A clipped flight keeps its
authored grade, and a later ordinary flight of the same kind replaces
earlier support in the overlap. The controller uses the installed floor
and rim records on the player's storey. It takes traction from the surface
supporting the hull, which can differ from the surface under its centre.

During play, SDL relative mouse motion updates the camera once per frame.
Movement and jump presses carry over to the next 15 ms movement command.
Moving door leaves advance before player movement. A local interaction can
start a resting leaf after movement, using the player's updated position for
the same obstruction checks. Each leaf gets at most one step per frame and
the renderer and collider share the resulting pose.

Switch clicks use the position selected by the original press, so a delayed
light change still sounds at the correct switch after the player turns away.

[Player gestures](../src/game/session/player_model/gesture.rs) start at interaction
dispatch. In first person a carried prop floats in front of the camera
without visible hands. The separate weapon view appears only for an
equipped weapon granted by the map and hides during a carry. On visible
mannequins, an accepted pickup follows the held item's visual identity.
Successful drops, passes and throws continue from the last grip. An
obstructed automatic release uses the same drop feedback. A blocked manual
release leaves the grip in place. A tool action or a new pickup can take
over immediately without waiting for the previous gesture to finish.

At load time, [ladder contact](../src/game/session/player_model/ladder.rs) pairs
a climb area with aligned fixed geometry when a prop has upright rails
and regular treads. Rung height, setback and rail spacing follow the
placement, including uniform scale. Otherwise the hands use the climb
area’s bounds and facing. Climbing speed, attachment and landing still
come from the controller.

A held tool leaves the other hand free to operate controls. A two-handed
load or magazine change keeps both contacts while the control still works.
The [cue table](../assets/audio/README.md#player-interactions) separates
handling from later physics contact. Native light toggles or explicit
sound actions supply their own click. A lever or switch falls back to
one click when its successful dispatch has neither.

Settings are the player's persisted preferences. The game's Settings screen
writes them to `settings.json`, and the game applies changes to the running
window, renderer and audio. Graphics changes use a non-blocking renderer
transaction. The game keeps the current world and pause state while the
renderer prepares replacement resources. With VSync off, Graphics shows the selected fallback
mode if the surface cannot use Immediate. The saved preference stays off.

Display separates common window sizes (logical pixels), monitor-supported
exclusive fullscreen resolutions, and refresh rates. Borderless follows the
desktop. Output Pixels reports the real drawable size, including Retina scaling;
Graphics Render Scale controls only the internal 3D resolution.

When you enter or leave fullscreen or borderless mode, or change the
fullscreen resolution or refresh rate, the game previews the change for ten seconds. Click
or press Enter to keep it. Press Escape or wait for the countdown to end
to restore the previous mode.

### Listening in a place

**Settings → Audio** stores Master, Ambient, Prop Sound, Effects and Music
as levels from 0 to 1. Music defaults to 0.50 and the other four to 1. Mute
preserves all five. Music zero leaves room sound and movement audible.
The [engine mix](ENGINE.md#room-acoustics-and-playback) keeps the score in
stereo, independent of world speed, spatial output mode and room reflections.
Pausing silences the local output and freezes the score cursor even when a
network match keeps running. Mute and Music zero let its clock continue.

The [shared player and Test Map audio](../src/game/session/audio.rs) listens at the
active camera for room air. Music follows the player's room even during
camera cuts. After 1.5 seconds in a scored room the track fades in over
6 seconds. Adjoining rooms with the same selection keep one cursor.
Leaving holds it for 1 second, then fades it out over 4 seconds. Returning
during the fade reverses it. Travel, world reset and Test exit clear playback.

One Ambient voice follows the nearest enabled rectangular or circular water
surface, measured in three dimensions. Ties favour the current region.
The source stays on water when two disconnected basins exchange priority.
A change of recording fades through silence. The quiet profile uses a
0.20 request trim and squared distance falloff between 1.25 and 7 metres.
Quiet air replaces the automatic room bed. Powered fluorescent fixtures
and fixed ducts retain their own positional sounds.

Effects covers walking, wading, swimming transitions, switches and doors.
A step samples the water column 5 cm above the feet. The body midpoint
governs swim transitions, with a 750 ms retrigger guard. The last wet
contact supplies the exit recording and position. Playback uses the foot
or surface contact while gameplay hearing uses a body position. Changing
a volume slider cannot change what a character hears. Pickups and physical
impacts use Prop Sound. A rendered ripple alone makes no contact sound.

## Map locks and player settings

A fresh install starts on High with Auto off. In **Settings → Graphics**,
use the arrows on **Graphics Quality** to choose a [preset](../src/engine/quality.rs).
Press Enter on that row to restore the selected preset after a customization.
Each selection applies all five unlocked choices together. Bloom, anti-aliasing,
field of view, character self-shadows, visual style and VSync keep their own values.

Characters and movable props use the [world's live diffuse field](ENGINE.md#real-time-lighting),
directional shading from nearby lights and material highlights by default.
Nearby characters cast animated shadows on floors and walls, with separate
contacts under each foot. Distant characters use soft directional footprints.
**Real character self shadows** restores per-pixel direct lighting, posed
visibility and full geometry shadows for characters at a higher rendering cost.

[Movable props](ENGINE.md#movable-prop-lighting) use directional lighting
and cast lightweight silhouettes on nearby floors and walls, including
when held or completely still. Small or distant props use soft footprints.
The character shadow setting leaves prop lighting unchanged.

| Preset | Scale per axis | Scene at 1920 × 1080 | Texture edge | Filter | Lighting | Reflections |
| --- | ---: | ---: | ---: | ---: | --- | --- |
| Low | 75% | 1440 × 810 | 1024 px | 4× | Simple | Simple |
| Medium | 85% | 1632 × 918 | 1024 px | 8× | Balanced | Medium |
| High | 100% | 1920 × 1080 | 1024 px | 16× | Full | Full |
| Ultra | 100% | 1920 × 1080 | 2048 px | 16× | Maximum | Full |

**Lighting** changes live illumination. Expand **Advanced** to adjust scene
scale, texture resolution, filtering and reflections independently. The
512-pixel low-memory option and Reflections Off are manual choices. Full
reflections work at any scale. Authored normals stay enabled on every tier.
The HUD stays at native resolution. The menu identifies custom settings,
pending or rejected changes and the effective 1× fallback when the adapter
cannot provide anisotropy. A texture resolution change stages a fresh upload.
Other choices use the [installed scene](ENGINE.md#graphics-budgets-and-residency).
A failed request leaves the displayed world available. Select it again to retry.

[`settings.json`](../src/game/settings.rs) stores the base `quality` and
independent `render_scale` (`75%`, `85%`, `100%`), `texture_quality`
(`low_memory`, `standard`, `ultra`), `texture_filtering` (`low`, `medium`,
`high`), `lighting` (`low`, `medium`, `high`, `ultra`) and `reflections`
(`off`, `simple`, `medium`, `full`). Missing choices derive from the saved
preset. The `auto` default for absent advanced values does not turn on
`auto_quality`. The old `lightmaps` key still accepts Off and Static as Low
and Full as High.

`PLACES_QUALITY=low|medium|high|ultra` temporarily selects a whole bundle.
`PLACES_LIGHTING_QUALITY=medium` and `PLACES_NO_REFLECTIONS=simple` illustrate
more specific overrides. `PLACES_NO_REFLECTIONS=1` disables reflections.
The scripted Low lighting switch takes precedence until cleared or replaced
by a player selection. Saving another preference leaves temporary overrides
out of the file.

A map may lock **visual style** and **texture filtering** independently. The
authored values live on the level as `presentation` and travel in the compiled
manifest. Each field is either omitted (unlocked) or set to one explicit
supported value.

The game resolves every player through one function:
[`game::presentation::resolve`](../src/game/presentation.rs). It returns the
map's value when locked, otherwise that player's saved value. Applying a lock
never writes `settings.json`. The Settings screen shows a controlled row as
`VHS (map)` or `16x (map)`, disables that one row, and leaves quality, lighting,
anti-aliasing, resolution, bloom and other independent options adjustable.
If a map controls filtering, you can change texture quality without changing
your saved filter. On an unlocked map, changing quality still selects its
matching filter preset.

The policy follows the loaded member:

- on a normal load, the new map's locks take over;
- on linked travel, the destination member's locks take over;
- when leaving for the menu, the player's own settings take over again;
- a failed load or cancelled transition leaves the current map's policy alone;
- when a field is unlocked, each player sees their own persisted value.

The authored type is [`PresentationLocks`](../src/engine/level/schema/presentation.rs). The
editor labels it **Map settings > Visual style: map lock** and **Texture
filtering: map lock**. The value is presentation-only; it does not change
resolution, screen mode, graphics quality, lighting, anti-aliasing or
performance preferences.

### Auto quality

**Auto Quality (60 FPS)** is local and optional. The
[game loop](../src/game/app/auto_quality.rs) rechecks the saved choice
against the physical drawable, adapter features, device limits, target costs
and any reliable working-set recommendation. The renderer charges native
targets and the installed world before selecting a ceiling. Without a saved
choice that fits, a trial starts at High or below. Temporary quality overrides
suspend tuning. VSync and frame limits stay under player control.

After 120 warm-up frames, the game compares actual frame intervals with
distinct asynchronous GPU samples. It measures drawable acquisition and
presentation separately from the upper bound on CPU work. Loading, menus,
focus loss, pauses, resize and resource transitions interrupt sampling.
Two consecutive 90-frame windows of GPU pressure can lower lighting one
tier and cap reflections at that tier's [lighting budget](ENGINE.md#pool-reflections).
Ultra steps down to High first. Reflections Off stays off. Scale drops
only once the lowest lighting and reflection budgets are in use.
The uncapped threshold of
15.5 ms leaves headroom below 16.67 ms. With display pacing, the threshold
rises above 18 ms. An explicit frame limiter or unsupported timing holds the
starting choice. A single upward trial restores scale first or raises lighting
one tier, including Ultra when the device has room. It requires four stronger
windows without display pacing or a prior reduction. Each change starts a 180-frame cooldown
and fresh sample history. Tuning ends after twelve windows without a change
or sustained pressure at the lowest settings. It cannot guarantee 60 FPS
on every system or in every view.

The game saves the switch and the settled, applied choices. A temporary trial
never replaces saved choices during an unrelated save. Disabling Auto or
editing a preset, scale, textures, filtering, lighting or reflections cancels
pending tuning. GPU time alone never reduces texture resolution.

For native diagnostics, `PLACES_BENCH=1` enables the
[scripted controls](../src/game/bench.rs). For example,
`PLACES_BENCH_QUALITY_CYCLE=30:low,180:high` selects bundles.
`PLACES_BENCH_GRAPHICS_CYCLE=30:scale=85%,60:textures=standard,90:reflections=simple,120:auto=on`
exercises each setter independently. These cycles use ready-world frames.

## Prop Hunt

Open a [configured map](EDITOR.md#prop-hunt), pause and choose **Open Map
to Local Multiplayer**. A guest opens **Explore**, chooses **Search for Local
Games** and selects the host. The map stays covered until the host can
assign teams. A player joining during a round waits for the next assignment.

- **Props** have a head start. Aim at an allowed stationary object within
  2.2 m and press the bound **Use** key. Leave space for the entire model.
  Copying keeps its orientation, scale, materials and emission. A refusal
  leaves the previous disguise intact.
- **Hunters** wait behind a covered view during setup. When the hunt clock
  starts, aim at a live Prop within 4 m and press **Use**. Walls and other
  objects block the aim. An eliminated Prop can only follow a living Hunter.
- The [host](../src/game/multiplayer/prop_hunt/host.rs) checks the visit,
  round, role, motion, sight line and action sequence. It sends each guest
  a separate view. Hunters receive visible bodies without a roster of secret
  roles or spectator targets. Normal tools and free cameras stay unavailable.

Finding the last Prop before the deadline wins for Hunters. A surviving Prop
at the deadline wins for Props, even when a tag arrives in that same update.
After a five-second result and one-second reset, players change sides and
respawn in the same lobby. Losing a team returns the remaining players to
waiting. A guest who loses the host leaves the session.

## LAN play

[LAN integration](../src/game/app/lan/mod.rs) connects the running app to
[multiplayer sessions](../src/game/multiplayer/session.rs). Multiplayer
owns [peer presence and chat](../src/game/multiplayer/presence.rs). The
[overlay](../src/game/ui/presence.rs) borrows that state for drawing.
[Player names](../src/game/settings/player_name.rs) and [key bindings](../src/game/settings/bindings.rs)
use shared settings rules. Horde runs [local gameplay](../src/game/session/zombie_horde.rs)
in the session and [network checks](../src/game/multiplayer/horde.rs) in multiplayer.
Both modes use the [same HUD](../src/game/ui/horde.rs).

From **Explore**, choose **Search for Local Games** and **Host a lobby**.
Select one to four installed maps and choose **Open lobby**. Guests join
from the local games list. The [catalogue worker](../src/game/app/map_import.rs)
checks each selected member and retains its exact revision. The lobby has
four seats including the host, limited by the smallest [Prop Hunt](#prop-hunt)
start capacity on the ballot. Opening a running map from Pause still allows
one guest on ordinary maps, three in Horde and one or three in Prop Hunt.

**Start voting** opens a 20-second vote. The [host](../src/game/multiplayer/lobby.rs)
keeps one replaceable choice per connection, including its own vote. A
departure removes that choice. Rejoining gives a player a new connection
and no vote. The host broadcasts the roster, remaining whole seconds,
totals and each recipient's own selection. At expiry it freezes one result
and chooses uniformly among all highest counts, including all-zero ties.

The [session worker](../src/game/multiplayer/session/lobby.rs) sends the
ballot and optional 16:9 previews up to 160 by 90 pixels on the admitted
connection. No map download is needed to vote. After the three-second
announcement the [game](../src/game/app/lan/lobby.rs) stages the winning
revision through normal world admission. Only a successful host commit
releases the package offer. Cancelling or failing preparation closes the
lobby. Guests check the announced member and title before the usual
package lookup or consent prompt. Each guest enters play after its own
world commit and initial shared state arrive.

The host owns the shared world and the Horde and Prop Hunt rounds.
Clients own input, audio and renderer settings. In ordinary group play,
the host sends the same level scene to each settled guest in that member
with the other guests' poses supplied by the shared player relay.

For co-resident players the host evaluates shared trigger and logic bindings.
The host seeds occupancy after restoring the destination bodies and player.
Only settled guests in that destination with a matching visit epoch, an
active connection and a pose less than one second old count. Seeding
records occupants without firing enter or exit actions. Later samples and
same-level resets use the live member. Only shared signals, doors and lights
use guest occupancy. Travel and checkpoints stay local to the walking player.
A cancelled or refused transition keeps the source visit and its held item.
A guest renders the host's animated mechanisms, including buttons, and
uses the existing shared light state. The host's scene carries latch values
in authored order so a guest exit can read them without replaying bindings.
A missing or stale visitor leaves the occupied set.

Each connection has its own session worker, visit, input sequence, pose
history and reliable response queue. The host assigns connection identities.
A guest can only move or abandon props leased to that connection. Other
observers receive host-driven replicas. A departure reclaims that guest's
leases and leaves the other visits and the shared run intact.

All computers need matching LAN builds. Discovery revision 9 advertises
available seats. [Session revision 12](../src/game/multiplayer/transport.rs)
carries bounded lobby, level, Horde and Prop Hunt messages. A connected player who quits sends Leave
after any partially written frame. Cancelling an unfinished join stops it
without entering gameplay.

The guest checks the offered member, length and SHA-256 before reusing a
local package. A download requires consent. The host sends bounded 64 KiB
data frames and a finish marker. Each positive data read or write renews
the ten-second idle limit within a 600-second stream deadline. Socket
readiness alone cannot extend it. Control frames retain fixed deadlines.

Download progress counts bytes written to staging. Verification checks the
stream digest, the staged file and the selected map before publication.
An existing destination is never overwritten. If a conflicting saved copy
blocks installation, turn off **Keep downloaded maps** and rejoin to use a
session copy. After download the host allows up to 180 seconds to receive
`Preparing`, then up to 180 seconds for `Ready` with the agreed digest and
member. Reuse skips the download and proceeds directly to preparation.
The [session worker](../src/game/multiplayer/session.rs) wakes on a local
decision or readiness signal and checks for premature peer data or closure.
The guest checks the published file and admits the offered member on the
same open handle, which remains pinned through readiness. The
[shared visit](../src/game/multiplayer/session/active.rs) resolves travel links
against one checked project index and validates each target manifest.
The layout and visit epoch still have to match before the players can interact.

For linked travel, each side checks the settled member and its links against
the agreed package revision in the background. A pending request gets one
fresh check after 15 seconds without a completed archive operation. A second
stall, a verification error or 60 seconds total ends the session with an
error. Leaving cancels outstanding checks. Results belong to one visit only.

Guest interaction prompts acknowledge a queued request. Only the host can
grant a pickup or change the shared state. A failed pickup leaves the guest's
hands free. On release, the game samples the prop without waiting for the next
100 ms motion update. The host publishes ownership changes ahead of ordinary
motion and reserves space for changed lights in each batch.
When a group resets, the host takes back only its affected props and advances
their versions. Old pickup and movement requests can no longer move them.

A host-approved guest interaction can display an authored message on that
guest's screen. Pending messages expire with the visit. The interaction
cannot change the host's player, checkpoint, level or run outcome. Linked
elevators and regrouping use their own travel checks.

The game samples level scenes every 50 ms and Horde scenes every 67 ms.
On Horde maps, the guest submits an aimed purchase request. The host checks
the current target and the buyer's balance. Maps with paid doors include
door motion and lock state in each Horde scene, including the first one
after joining. The guest verifies the quota for the host's round against
the [map's rules](ENGINE.md#zombie-horde-progression). During a configured
break, the host publishes the completed quota until the next round begins.
All HUDs show **INTERMISSION** from that same state. Guests never run
a separate wave timer. A purchased door's unlocked state removes the leaf
and its collision on every client until the match restarts. A living host
continues to recover health during the pause menu while guests are connected.

The host releases one installed board per successful strike. Guests receive
each board's attachment state and loose pose. The climb can start only when
the entry has no attached boards. Each client samples the window climb at
the host's phase. A fallen actor
keeps its identity and receives a physical pose from the host. If joint
data exceeds the 96 KiB Horde frame budget, the host first sends rigid
downed poses for zombie bodies, then for robot bodies if needed. Neither
fallback changes the host's simulation or the recipient's inventory.

An interaction can bring the next snapshot forward at most once per 200 ms.
The [session worker](../src/game/multiplayer/session/active.rs) forwards the newest
complete scene and accounts for the 33 ms pose interval when waiting for
socket activity. These intervals describe scheduling, not network delays.
During a hitch, an existing avatar holds its last pose until a new sample,
travel or session teardown. The host still requires fresh poses for aiming.

The [transport](../src/game/multiplayer/transport.rs) polls for writes as
well as reads when output remains after a bounded step. A new pose can pass
a queue of host world records at a message boundary. The records keep their
order, and travel, waves and aimed actions preserve their pose dependencies.

The [peer pose](../src/game/multiplayer/play.rs) carries airborne stance even
at zero horizontal speed. Standing jumps and running jumps use the same
takeoff and landing clips. The game still controls height and ground contact.

The pose message
carries [hand state](../src/game/session/player_model/hands.rs) with a held item key,
target grip rotation, a short gesture and progress, travel state and tool
phase. The owner converts the view-relative hold to R2’s forward axis.
Observers use this rotation only to choose the same sides of the object,
even when joining during a pickup. Ladder indices
resolve against each client's loaded level. A pistol slide, magazine and
trigger track the owner's cycle, lock and reload state. A guest sees the
Horde robot's trigger pull when its replicated round count falls. The
receiver fits to the displayed item using its own joint transforms.
Ordinary host scenes identify actors holding crowbars or pistols and
carry the elapsed part of each pistol cycle. A guest fits these models
to its sampled sockets without advancing AI, firing or applying damage.
For a handoff the host sends the carried item's key, socket name, live
relative pose and final grip rotation. The guest places the existing
movable model on the sampled hand. The final rotation keeps both palms
on the same faces during the lift, even for an actor spawned in play.
The normal physics pose becomes visible again on release. Retiring a
hidden pair keeps both meshes hidden while the host retains the item.
Ownership, attack traces and inventory still use their existing authorities.
An ordinary guest request has no individual reply, so a successfully
queued button attempt gives local feedback. Shared light controls wait
for their versioned acknowledgement. A priced door waits for the host's
purchase notice and the unlocked leaf. Both retain the original hit if
the guest turns before the response arrives.

Press Wave (default **K**) to raise the mannequin’s `hand.R` while standing
or walking. Press again to restart from the visible arm pose. The local and
remote mannequins use the same 2.4-second gesture. A fresh peer wave can
finish while the receiving game is in the background. A host sends its wave
to each direct visitor. Horde snapshots relay fresh, accepted guest waves
once per connection sequence, even while the host is down or in the
pause menu. A paused or reset view consumes the gesture without replay
when the player returns. At a shared spawn, the first-person camera
omits an overlapping peer body and tool until the eyes separate. The
actor remains available for collision and hit queries.

The package carries the authored level, including map locks. A guest does not
need a separate "map settings" message: it reads the same validated member from
the transferred package and resolves it against the guest's own saved settings.
That is why an unlocked field can differ between host and guest while a locked
field agrees for both.

Relevant implementation areas:

- discovery and exact package matching:
  [`src/game/multiplayer/package.rs`](../src/game/multiplayer/package.rs);
- session handshake and transfer:
  [`src/game/multiplayer/session.rs`](../src/game/multiplayer/session.rs);
- host authority and shared world state:
  [`src/game/multiplayer/shared_world.rs`](../src/game/multiplayer/shared_world.rs);
- guest scene projection:
  [`src/game/multiplayer/scene.rs`](../src/game/multiplayer/scene.rs);
- local game menus and join flow:
  [`src/game/app/lan/mod.rs`](../src/game/app/lan/mod.rs) and
  [`src/game/app/lan/join.rs`](../src/game/app/lan/join.rs).

Leaving a session stops the session, unloads the map, and clears the map policy
before the menu returns. A transferred package is not a second
source of player preferences.

## Paths and content

The game reads its asset payload from `assets/` and writable map/settings data
from the platform user directory. `places --paths` prints the resolved asset,
data, config, cache, levels and settings locations. `places --list-levels`
prints installed map identities without opening a window. `--import` installs a
package through the same checked boundary used by the menu.

Development maps should be edited in `maps/projects/`; `maps/compiled/` is a
convenience for loose local exports, not the canonical source. The player loads
compiled packages, not the editable JSON.

## Reference

- Application entry point: [`game::run`](../src/game/mod.rs)
- [Frame loop](../src/game/app/mod.rs) and [world commit](../src/game/app/load_commit.rs)
- Player settings: [`src/game/settings.rs`](../src/game/settings.rs)
- Effective map presentation: [`src/game/presentation.rs`](../src/game/presentation.rs)
- Game/UI settings rows: [`src/game/ui/settings.rs`](../src/game/ui/settings.rs)
- LAN discovery and transfer: [`src/game/multiplayer/`](../src/game/multiplayer/)
- Discovery and loading: [`LevelManager`](../src/engine/loader/manager.rs)

See [ARCHITECTURE.md](ARCHITECTURE.md) for the complete editor-to-game flow and
[EDITOR.md](EDITOR.md) for authoring controls.
