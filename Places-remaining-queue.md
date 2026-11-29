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

### 41. Make accepted scene edits fit the on-disk size limit
Preflight the actual output bytes before writing. Keep pretty JSON by default, with deterministic compact output when an otherwise valid scene would exceed the 32 MiB limit after indentation. Check the manifest's 256 KiB boundary separately without changing the exact encodings used by game-mode filenames or manifest recovery. Verify near-limit save and reopen preserves values, unknown fields, and the previous file on failure.

### 42. Share level JSON validation across entry points
Align editor open/import/save and standalone/project compiler checks for duplicate keys, number precision, and known metadata. Diagnose stale flicker links and invalid package title or author before build work. Point errors at the file and field. Preserve unknown fields and intentional project-only rules. Verify valid and invalid fixtures produce consistent results across the relevant entry points.

### 43. Remove repeat parsing and validation from editor and compiler paths
Reuse validated scene data when opening and saving. Reuse validated source snapshots through compiler staging and per-member work without weakening final exact-byte checks, cancellation, or path safeguards. Measure before and after on small, medium, large, and multi-map sources, using static-only compiler runs. Check p50/p95 and peak memory, exact source recovery, and refusal to publish if inputs change.

### 44. Keep light, trigger, and water references stable across edits
Normalize blank IDs consistently between the editor and runtime. Preserve existing ID references when an edit deletes or reorders entries, including positional water IDs where applicable. Keep array order and numeric precision intact. Verify targets still resolve to the same objects after supported edits, undo, and reopen.

## Internal test-map cleanup

**Run after level JSON items 41–44.** Recount the internal demo and benchmark maps and update the inventory. Trace CI, scripts, documentation, release routing, and manual test coverage. Remove only checked-in test maps whose coverage is obsolete or demonstrably duplicated; update references and verify the retained workflows. Keep unique benchmarks and fixtures, public maps, archives, and local or user-authored work. Report what was removed and what remains.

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


### 65. Add horizontally ribbed windows that refract the live scene
After the active runtime performance pass, add an original Places-style horizontally ribbed glazing preset to the existing wall-window workflow. The reference shows translucent cool-toned panels in a light metal frame, with horizontal bands visibly shifting real silhouettes. Refract the scene behind the glass from either side as the player or objects move; do not substitute a static texture, blur-only opacity, or a fake image. Prefer a bounded, depth-aware scene-color approach, sharing existing resources when safe and avoiding extra work on maps with no visible refracting glass. Preserve clear glazing, water, reflections, existing map behavior and editor save/reopen. Make the preset selectable by name in Basic mode. Verify with a contrasting moving subject and foreground occluder from both sides in an editor-authored fixture; check pane edges, several viewing angles and the cost with and without a visible pane. Do not change an existing map or run a full Mall bake for this feature.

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
