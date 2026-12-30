# Approved concrete mannequin R2

`model/mannequin.glb` is the exact approved export pinned in
`assets/completed-models.json` (SHA-256 `6627807d4cddf7331cc7f96b03adb43f3686af71366bc8dc257f881b6ddf1156`).
It uses metres, +Y up, +Z forward and a floor-centred rest origin. Preserve the
existing catalogue envelope, physics/navigation values and black preset tint.
The opaque fitted 1024² `textures/mannequin-skin.webp` matches its embedded WebP.
Historical source sheets are retained; do not repack the new UV layout.

The original `pose_stand`, `pose_arms_up`, `pose_arms_forward`, `walk`, `run` and
`run_arms_forward` interfaces remain. All 17 original body rest transforms are
unchanged; 20 finger descendants extend the rig to 37 joints. Walk is in place
at 1 m/s reference, run/run_arms_forward at 2.244582 m/s. Zero-duration poses
hold at time zero. Ordinary idle/walk selection must not select carry variants.

New loops: `carry_idle`, `carry_walk`, `seated_idle`. New one-shots:
`door_open_push`, `door_open_pull`, `door_close_push`, `door_close_pull`,
`pick_up_tabletop`, `set_down_tabletop`, `pick_up_floor`, `set_down_floor`,
`sit_down`, `stand_up`. The embedded manifest is authoritative for duration,
loop/kind/reference speed and reference events. Map route/action loop overrides
remain explicit. One-shots clamp at their endpoint.

Door clips contain baked root displacement. The native review retains it
against a fixed actor anchor, including the open-push/close-pull pair's matching
nonidentity endpoint. Do not both retain it and transfer it to actor movement.
Existing posed `glow.socket` attachments work on body and finger nodes. The
same base palette drives physical pickup, handoff and tool sockets. Keep its
keys and rest transforms intact when adjusting the visible grip.

## Hand animation source and export

[Handcraft](https://github.com/kevintngo/handcraft/tree/af2c578e6489afe88bf5dcc092a5da5cac11be68)
is pinned at `af2c578e6489afe88bf5dcc092a5da5cac11be68`. Retain Kevin Ngo's
MIT license and the upstream Three.js notice in
[THIRD_PARTY_LICENSES.txt](../../../THIRD_PARTY_LICENSES.txt). Use
[`library/bindings.json`](https://github.com/kevintngo/handcraft/blob/af2c578e6489afe88bf5dcc092a5da5cac11be68/library/bindings.json),
`library/catalog.json` and `library/hands.glb` from that same revision as
offline inputs. Only [the adapted motion](model/mannequin_hand_motion.glb)
ships with R2.

1. Inspect the bind skeletons and the selected left and right finger channels
   in glTF coordinates. In Blender, use separate collections for source and
   destination, metric scale 1, 60 fps, and preserve the imported armature
   rest axes. Blender's Z-up conversion must cancel on export. Avoid applying
   a second axis conversion or baking the source wrist or prop track.
2. R2 faces +Z. From the character's viewpoint negative model X is right.
   Handcraft `r` drives R2 `hand.L` descendants, and `l` drives `hand.R`
   descendants. For each of `thumb`, `index`, `middle`, `ring` and `pinky`,
   the source chain `<digit>_01_r` → `_02_r` → `_03_r` maps to
   `<digit>.01.L` → `<digit>.02.L`, likewise for the other side.
   Each wrist has fifteen source rotations and ten destination rotations.
   The palm and both wrist binds stay on R2.
3. Express each chain relative to its wrist. The proper basis change is
   `B(x,y,z) = (−z,x,−y)` from Handcraft to R2. For each target joint use
   `B × source_pose × inverse(source_bind) × inverse(B) × R2_bind` with
   cumulative rotations, then remove the posed destination parent rotation.
   For link two, accumulate the full middle joint and slerp the distal joint
   from bind toward its keyed rotation by 0.42 (thumb 0.47). This folds the
   tip bend into the last available segment without changing any length.
4. Align the two takes on their contact windows. In Blender pose mode, check
   the skinned mesh from the owner, opposite side and above. Aim the local
   +Y finger axes around the actual cross-section. Reduce curl on box faces,
   oppose the thumbs, keep the index clear of the trigger guard until pull,
   and check the support grip against the extracted magazine. Keep each
   take's approach, stagger and release. The lift pairs `CarryBar_r` at frame
   65 with `HelpLift_l` at 95, retaining the settled hold through frame 130.
5. Bake only local quaternion rotations on both sets of ten finger bones.
   Keep contact keys and reversals, remove redundant samples, and choose
   quaternion signs continuously. Write glTF 2.0 binary with the exact node
   names, order, parentage and rest transforms of
   [the travel supplement](model/mannequin_travel_motion.glb). The final pass
   writes selected samples into this hierarchy with LINEAR interpolation
   and seconds relative to the first frame. Exclude meshes, materials, skin
   data, unused actions, translations, scales, wrist and body channels.
   The [loader](../../../src/engine/props/humanoid_motion.rs) checks the rig
   and exactly one rotation per destination finger joint in each mask.

## Action mapping

The ranges below use source frames at 60 fps. Each `hc_` clip is an internal
finger layer. The [authored cues](../../../src/engine/render/common/character/hands/authored.rs)
and [player targets](../../../src/engine/render/common/character/hands/targets.rs)
choose its phase. A pose can hold any sampled phase while the body continues
moving. The base and black mannequins, all eight player colours, custom
tints and the fitted man, woman, zombie, robot and scientist skins share
the same R2 hierarchy. Only the first-person weapon view uses the
character skin for local arms.
The third-person mannequin form uses its own instance of the same rig.
Other transformation models keep their own skeletons and tool rules.

| Clip | Handcraft source | Use |
| --- | --- | --- |
| `hc_rest` | Rest 0–222 | Empty, unused or returning hand during idle, seated movement, walk, run and crouch. |
| `hc_cup` | Cup 0–129 | Reach to floor or surface, use or activate a prop, one-hand carry, bottles and the two grips of a tall narrow load. |
| `hc_pinch` | Pinch 0–73 | Small thin pickup. |
| `hc_lift` | CarryBar / HelpLift 0–130 | Floor and tabletop pickup, carry, stocking, set-down and broad loads. Thin dishes turn the palms upward under the rim. |
| `hc_round` | Sloper 0–78 | Opposed palms on bowling balls and round loads, partial curl for forward arms. |
| `hc_offer` | OfferRing 0–212 | Drop, obstructed release and pass to another actor. |
| `hc_toss` | Toss 0–148 | Throw or bowl, continuing from both previous contact points when applicable. |
| `hc_handle` | Handle 0–81 | Door handles, panel levers, machine support, repair, shafts, crowbar hold and swing, pistol magazine support. |
| `hc_trigger` | Cover 66–100 | Pistol grip, ready index, player and NPC shots, empty pull. |
| `hc_press` | Press 0–59 with Point 42 | Light switches, buttons, elevator and reward controls, machine operation. |
| `hc_brace` | Halt 0–48 | Push a door, lean on a counter, swim, exit water, jump, land, clamber, regain balance, arms up, shrug and speech accents. |
| `hc_rail` | Rail 0–74 | Alternate hands on the front edge of each rung, then turn the palms outward around the upright rails. |
| `hc_wave` | Wave 0–154 | Player wave and authored one-arm or two-arm waves. |
| `hc_point` | Point 0–171 | Directional point and activation beyond arm reach. |
| `hc_beckon` | Beckon 0–157 | Beckoning curl and return. |

`hand.R` remains the working socket for authored mannequin tools, the
player wave and most authored one-hand actions. On visible player
mannequins, one arm can lift while the other reaches for a control.
First-person carry shows only the prop. Contact follows the rendered item
and its physical size. Distant controls keep their authored use range.
Beyond the mannequin’s reach (1.03 m at unit scale), the player points
toward the target. During reload, the opposite hand takes the magazine as the grip
turns inward and returns it on the insertion cue. Toggling a flashlight,
walking over a magazine and stepping on a pressure plate do not involve
a hand-held prop. Ragdolls retain their physical poses. Models without
the R2 finger chains keep their own animations.

## Original mannequin delivery

The complete approved Blender/GIMP sources, animation manifest,
`FUTURE_INTEGRATION.md`, alignment data and QA are in the canonical Downloads
asset integration delivery under `Accepted/Mannequin-R2/`. Original pending-review
language in immutable source documents is superseded by its approval note.
`maps/projects/mannequin-r2-review/` is the editable opt-in native fixture; no map bake
is required by ordinary tests or CI. See [docs/reports/release-0.12.0.md](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.12.0.md#asset-integration-0120)
for native evidence and retained limits. Rejected V1 and Spoonerman candidates
are excluded.
