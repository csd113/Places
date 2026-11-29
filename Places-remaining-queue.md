# Places: remaining work

**Queue status.** Work on `0.14.0-dev`, on items Connor has approved. Sync to the current branch and check issue status before starting. This file tracks remaining work only; completed entries are preserved in Git history. Item numbers stay stable across cleanups. Keep deferred items deferred. Finding numbers refer to the internal review.

## Harness instructions

1. **Implement with Sol 6.2 High by default.** Use Extra High only when needed. Use a fresh Codex context for each item, with its scope, dependencies, known evidence and acceptance checks. Hand over narrow diffs and exact paths. Keep one source writer at a time and one canonical checkout per machine. Use independent agents only where work does not overlap.
2. **After every item, run a separate Sol 6.2 Medium code audit.** Use a fresh reviewer context and the exact diff or commit. Review correctness, idiomatic Rust, regressions and whether any new tests protect current behavior. For research, documentation or map-only items, review the actual deliverable and confirm there were no unintended code changes; do not invent a test suite. Add actionable findings to the **next runnable queue item** with the affected paths and the required check. If a finding blocks acceptance, keep the affected issue open until fixed and verified. If there is no next item, append a short follow-up.
3. **Mark off completed work on GitHub.** After focused validation and independent review, commit and verify the push to `0.14.0-dev`. Check off the queue item in this file, update the corresponding GitHub issue checklist and close the issue as completed only when its applicable scope is finished. Do not close a multi-item issue from a partial pass or treat an unverified fix as complete. For items without a linked issue, the GitHub queue file is the record; do not create a ticket just to close it.
4. **Purge task temp files immediately after closeout, including failed or canceled runs.** Remove disposable bakes, caches, staging directories, logs and generated scratch files from the machine where they were made. Run `cargo clean` on the exact task-owned, idle target/build directories once deliverables are out of them. No archives, duplicate caches or recovery indexes for reproducible output. Preserve source work, requested deliverables and only the exact inputs an unfinished dependent item still needs; purge those temporary inputs after that dependency is done.
5. **Avoid rework.** Prefer compact editor-authored fixtures and narrow checks. Use the direct executable, not an `.app`, for Mac playtests. Author maps manually in the editor; the built-in compiler may export editor-saved maps. Keep required large bakes together behind their compiler fixes; move only a blocked large-map check into that pass, not the independent code work. If a reported bug cannot be reproduced after a bounded check, record that outcome and keep moving. Do not turn full Windows/Linux validation into a gate for this queue. No force pushes, merges to main, releases, routine writeups or new reference documents unless explicitly requested.

## Release blockers and compact checks

## Level JSON correctness and performance

Audit baseline: [`b58a3a2f`](https://github.com/csd113/Places/commit/b58a3a2fd1d6d04e52c3ba3f98d411cbbac80f35). Keep v1 JSON and readable scene output by default. No bulk map rewrite, full Mall export, or full lighting bake.

### 40. Prevent concurrent editor saves from overwriting changes
Use the existing project writer lock for ordinary Save and Save All, holding it through conflict checks and publication. Preserve unsaved buffers and report exactly which files saved if Save All stops partway through. Verify two editor instances cannot silently overwrite each other and that partial failure leaves remaining edits available.

### 41. Make accepted scene edits fit the on-disk size limit
Preflight the actual output bytes before writing. Keep pretty JSON by default, with deterministic compact output when an otherwise valid scene would exceed the 32 MiB limit after indentation. Check the manifest's 256 KiB boundary separately without changing the exact encodings used by game-mode filenames or manifest recovery. Verify near-limit save and reopen preserves values, unknown fields, and the previous file on failure.

### 42. Share level JSON validation across entry points
Align editor open/import/save and standalone/project compiler checks for duplicate keys, number precision, and known metadata. Diagnose stale flicker links and invalid package title or author before build work. Point errors at the file and field. Preserve unknown fields and intentional project-only rules. Verify valid and invalid fixtures produce consistent results across the relevant entry points.

### 43. Remove repeat parsing and validation from editor and compiler paths
Reuse validated scene data when opening and saving. Reuse validated source snapshots through compiler staging and per-member work without weakening final exact-byte checks, cancellation, or path safeguards. Measure before and after on small, medium, large, and multi-map sources, using static-only compiler runs. Check p50/p95 and peak memory, exact source recovery, and refusal to publish if inputs change.

### 44. Keep light, trigger, and water references stable across edits
Normalize blank IDs consistently between the editor and runtime. Preserve existing ID references when an edit deletes or reorders entries, including positional water IDs where applicable. Keep array order and numeric precision intact. Verify targets still resolve to the same objects after supported edits, undo, and reopen.

## Runtime performance audit follow-ups

Audit baseline: [`710e0474`](https://github.com/csd113/Places/commit/710e04741c88f6a9745d83e9f26aba7325be75f2). These are desktop runtime items, not GitHub issue numbers. They do not reopen the bottle fixes already measured separately: batching fracture renderer updates, caching moving-prop wake sweeps, and batching fracture-only physics query refresh. Use a baseline that already includes those fixes when benchmarking overlapping hot paths.

**Required for every item below (45 and 47–61).** Implement each code fix with **GPT-6.2 Sol Extra High**. Run a fresh, independent **GPT-6.2 Sol Medium code review** on the exact diff or commit. Resolve blocking findings and have subsequent code changes re-reviewed. Demonstrate an **individual, repeatable improvement** with a paired release-build A/B that isolates the change. Overall FPS is one valid result, not a requirement. A repeatable reduction in a relevant cost such as CPU or GPU time, memory, allocations, or I/O on a representative workload also qualifies. Use matched settings and repeat runs to distinguish the gain from noise. Record FPS, p50/p95/p99 frame times and worst hitch when relevant, and check an unaffected control. Show the measured cost of the targeted work; a counter alone or a combined result without attribution is not enough. Preserve visuals, physics, and gameplay, and do not land a material regression. For native frame measurements, hold hardware, editor-authored workload, camera path, simulation, resolution, renderer options and instrumentation constant; disable V-sync, caps and verbose traces; record the actual present mode and drawable size. If there is no repeatable improvement and no justified follow-up, close as not adopted and record why in the closeout commit. No full Mall bake or export for these checks.

### 45. Reuse unchanged moving-object shadow data
Reopened under the measured-improvement rule. Finish the current item 47 run first; revisit this before starting item 48. Reuse caster records and inverses where transforms and mesh identity match, and avoid mesh-residency scans on pose-only changes. Preserve old/new dirty bounds, self-exclusion, ordering and transmission. Check the independent review's failed-membership concern: stage mesh residency and counters so an invalid caster cannot leave partial updates. Measure caster synchronization separately from receiver refresh and sampling. Use a bounded, busier editor-authored scene to compare scaling, retain a simple control, and report targeted CPU and whole-frame results separately (`render/common/dynamic_visibility.rs`).

### 47. Reuse instanced visibility per draw group and view
Index slot-to-group membership and reuse visible instance runs across compatible submeshes and statistics. Check the static instance path too. Preserve material compatibility, draw order, and separate camera, shadow, and reflection views. Count membership probes, cull tests, and CPU draw encoding (`render/wgpu/dynamic.rs`, `render/wgpu/world.rs`).

### 48. Skip detailed visibility statistics when no one requests them
Avoid repeating post-submit geometry visibility scans in ordinary play. Keep benchmark and opt-in diagnostic counters fresh and semantically identical. Measure the normal path with instrumentation independent of the detailed-statistics switch (`render/wgpu/renderer.rs`).

### 49. Skip heavy/light solver-profile pair checks that cannot qualify
Use actual eligible body masses to rule out threshold crossings before computing swept bounds or scanning pairs; profile local candidate filtering for genuinely mixed masses. Preserve the 32x/256x thresholds, first-contact expansion, held/sleep rules, and hysteresis. Measure equal-mass and mixed stacks and record pair checks (`physics/contact_solver.rs`).

### 50. Refresh only changed collision bounds during ordinary physics steps
Track dirty handles and refresh at the existing query deadlines. Remove provably duplicate player pose writes and avoid mutably touching unchanged door/NPC proxies. Verify new and re-enabled bodies, carry previews, crouching, mechanism motion, and rays still see current bounds. Count visits vs. changed bounds before wake checks, within substeps, and after solving (`physics/world.rs`, `physics/collision.rs`).

### 51. Limit player wake checks to nearby dormant bodies
Use a conservative spatial query rather than checking all dormant props, retaining the exact contact and penetration tests and stable key order. Keep the all-dormant wake path working. Compare crowded rooms with most props far from the player (`physics/activation.rs`).

### 52. Resolve Tall Guest prop release identities once
Eliminate the repeated linear body-to-entity scan by sharing the lookup with prop observation or indexing stable body keys. Preserve handle generations, release serials, and held, reset, and despawn behavior. Measure 32/128/256 props with and without a Guest (`entities/mod.rs`, `game/app/item_runtime.rs`).

### 53. Avoid duplicate actor-frame publication
Track actual pose and visual changes and coalesce complete list rebuilds only where no intervening gameplay consumer needs the intermediate state. Test an idle Feltling with an active route or fade; preserve action, route, mechanism, and reset ordering (`entities/mod.rs`, `game/mod.rs`).

### 54. Skip unneeded swept trigger snapshots and reuse bounds
Compute identical bounds once and build full swept paths only for actual item-aware trigger consumers. Keep current transform and release observations needed elsewhere. Compare no triggers, player-only triggers, and item triggers; preserve swept crossing and ordered occupancy edges (`physics/trigger_path.rs`, `entities/volumes.rs`).

### 55. Reduce repeated prop pose and visibility lookups
Use stable ID-to-slot lookup and avoid redundant unchanged publications where safe. Preserve first poses, interpolation, visibility changes, restoration, globe effects, and reindexing. Count lookup probes and time this narrow path separately from dynamic lighting (`game/app/item_runtime.rs`, `render/wgpu/renderer.rs`).

### 56. Reuse bounds and unchanged uniform data in dynamic GPU sync
Profile the CPU assembly pass and reuse exact cached world bounds. Only pursue dirty-input tracking if measures justify it; preserve blacklight, caustics, receiver gains, and existing GPU write deduplication. Measure CPU assembly and committed upload bytes separately (`render/wgpu/dynamic.rs`).

### 57. Gate optional contact bookkeeping on actual demand
Avoid repeated linear pair deduplication for unused trace and bowling data, or use indexed bounded entries where capture is needed. Preserve hit/audio/onset processing, max impulse, caps, and stable order. Compare normal play with traces off against an active bowling rack (`physics/world.rs`, `game/app/mannequin_bowling.rs`).

### 58. Skip water response scans on worlds with no water
Short-circuit prop-water processing when there are truly no water volumes. Do not treat authored but disabled volumes the same; retain wet/dry transition cleanup. Compare a dry prop-heavy fixture and verify enabled/disabled water behavior in a control (`physics/water.rs`).

### 59. Reuse collision context across Feltlings and Tall Guests
Reuse invariant door, collider, and locomotion data, build orphan-release context only when needed, and skip empty Guest work where no publication is required. Preserve self/prey filters and the order in which later actors see earlier accepted motion. Count allocations and copied records (`entities/feltlings.rs`, `entities/mod.rs`).

### 60. Avoid eager visibility rays when scripts do not need them
Resolve or memoize visibility on demand against the same pre-script snapshot. Preserve scripted Patrol's separate consumer, original ray semantics, and moving-door visibility. Compare scripts that query actors with ones that do not (`entities/mod.rs`, `ai/perception.rs`, `ai/tasks.rs`).

### 61. Share visibility setup across flashlight rays
Reuse the current scene snapshot and indexed posed-character data for one coherent ray batch. Keep individual rays, self-exclusion, and invalidation after scene mutations. Measure with the flashlight active and multiple responding actors; preserve visual and gameplay results (`render/wgpu/renderer.rs`, `lighting/flashlight.rs`).

## Audio, HUD and environment work

### 62. Give all humanoid NPCs the same default animation set
Finish the Mall stocking Feltling's pickup, walking carry, and placement first. Use the Dot's cloud Blender for animation authoring. Keep the existing mannequin clips and their playback unchanged. Reuse compatible motions, retarget copies when required by another rig, and craft only missing motions. Bind real motions to each current humanoid rig and enforce the same inventory for future rigs:

1. Relaxed idle, weight shift, look around, notice, and turn to face.
2. Walk, jog, run, start, stop, turn in place, sidestep, and step back.
3. Crouch down, crouch idle and walk, stand up, ascend and descend stairs, step over a low obstacle, land, and regain balance.
4. Sit down, seated idle/look/talk, lean forward, and stand up.
5. Reach and pick up from the floor or a surface; one- and two-handed idle and walking carry; place down, hand over, drop, and throw.
6. Open and close doors, press buttons, pull levers, operate machines, lean on counters, and stock shelves.
7. Wave, nod, shake head, point, beckon, shrug, and talk/listen with small gestures.

Eligibility requires a bipedal model with exactly two arms, two legs, and a head. The explicit creature exclusions still apply even if a rig meets the anatomy rule. Tall Guest, ghosts, cats, jumping pumpkins, fish, seagulls, crabs, rats, and cockroaches are excluded from this humanoid standard; retain their creature-specific motions. This does not change the separate ragdoll scope in item 63. The suggested reactions and floor get-up set is not a default requirement; do not remove existing specialized motions. Verify the roster, retargeting and actual motion playback, including hand-to-prop contact and seat height. Do not expose clips a rig cannot play or increase unconditional work for inactive actors. No Mall export or full bake for this check.

### 63. Give every character entity physics-driven ragdolls
Cover all current character rigs, including non-humanoid creatures, and provide a validation path for future characters. Verify the handoff from live pose, collision profiles, joint limits, stable rest, interrupts, resets and cleanup. Keep this distinct from humanoid animation parity; a baked fall does not replace physics. Use the Dot's Blender for any required asset authoring. This is follow-up scope, not a prerequisite for publishing the finished, unbaked Mall.


## Closed experiment: editor automation API

**Failed and closed.** The Windows shop-light preflight at GPT‑6.2 Sol High produced identical edits and one-step Undo/Redo, but the paired API used 684,406 whole-task tokens versus 308,293 for Desktop Computer Use. The optimized rerun measured the Desktop arm at 306,802 tokens. Its API attempt ended before pairing or editing and spent 422,346 tokens, so it did not yield a valid optimized pair. No formal cohort ran. The API and its planned follow-ups are retired; native editor workflows remain supported.

## Research only, then multiplayer

### Follow-up: Rust 1.100 feature review
**Research only.** Verify the exact Rust 1.100 stability and platform/toolchain requirements for the never type (`!`), allocator-aware collections (`Allocator`, `Vec`, `Box`), and the proposed `core::mem::DropGuard` helper against official release notes and API stability attributes. Check the latest Places toolchain pin and only recommend APIs actually usable on it. Identify concrete call sites, compare existing patterns, and explain what to adopt, defer, or skip. Favor simplification for impossible branches and cleanup paths. For custom allocation, identify measured allocation pressure and assess ownership, failure behavior, portability, and maintenance before recommending a prototype. Do not refactor, change the Rust pin, add dependencies or start a rollout from this review.

### 30. [GitHub #15: Multiplayer and in-session text chat](https://github.com/csd113/Places/issues/15)
**Deferred until the runtime FPS passes (queue items 45–61) are done.** Leave GitHub #15 open. The first multiplayer demos use the saved Mall project as the test map. Finish and validate the Mall in the editor now, but keep it unexported and do not run a full Mall light bake. This entry does not start multiplayer work. Define a bounded join/host/leave and reconnect flow, synchronize movement and visible players, choose and document the shared interactions and world state, and add in-session text chat. Validate two players together and cleanup/reconnect under latency or disconnection. Do not broaden into unrelated engine or account work.

## Documentation and standalone showcase

### 32. [GitHub #43: Technical architecture and API documentation](https://github.com/csd113/Places/issues/43)
**Deferred.** Leave GitHub #43 open. The issue explicitly requests documentation, but the newer standing direction is **no routine task reports or reference sheets**. Reconcile that before writing. Cover current engine/game/editor/compiler responsibilities, shared ownership and important data contracts, and the real editor → compiler → package → player path. Verify links/examples against current code and prefer concise maintained content to copying the issue’s historical multi-document scope verbatim. This isn’t an architecture rewrite.

## Not in this queue

- GitHub #27–#31 are already closed as completed. Do not reopen, replay their old checklists or restore their work as separate tasks. Only overlapping checks independently required by an active issue still apply.
- GitHub #44 and #36 are closed as not planned. The separate Windows RTX study (#57), source-split recommendations (#56), and other unselected future features remain out of scope.
- Published PocketCHIP and zombie texture work, the completed FPS/compiler rounds, test-pruning recommendations and prior Mac/Razer cleanup are not new tasks. GitHub #50/#51 are furniture issues, not the internal NPC findings with the same numbers. Nothing here starts or resumes a run.
