# Places: remaining work

**Queue status.** Paused after two-player LAN Zombie Horde. Multiplayer Wave is next when the queue resumes. Work on `0.14.0-dev`, on items Connor has approved. Sync to the current branch and check issue status before starting. This file tracks remaining work only; completed entries are preserved in Git history. Item numbers stay stable across cleanups. Keep deferred items deferred. Finding numbers refer to the internal review.

Item 69 (arched entrances) was verified complete at `9e05fba0`. Item 62 (Feltling carry and shared humanoid motions) was completed before lighting issue #64. Santa’s expanded animation set is deferred. Santa retains the original `idle`, `walk`, and `wave` clips.

Item 70 (zombie smack and hit reaction) was verified in the native Mac Encounter Lab at 30 and 60 simulation steps per second. The HUD lost one half-heart on the rendered contact frame. Verification covered out-of-reach misses, crowbar recoil during pursuit and wind-up, overlapping zombies, clearing during wind-up, death and respawn. The corpse-sleep regression test passed. The carry-reset test failed at the base revision as well as with this change.

Item 71 (opt-in starter pistol) was verified in the native Mac Encounter Lab. The editor-saved fixture covered rapid and held input, empty and tactical reloads, both developer ammo modes, the HUD and magazine pickup. Forty-four qualifying hits retained the newest 30 marks. A miss preserved them, an entity mark followed its owner, and a map reload cleared the marks. The pistol-equipped robot held and navigated, paused fire while its sightline was blocked, then resumed against the listed zombie. The disabled map retained its existing crowbar and zombie contact and flinch behavior.

## Harness instructions

1. **Use GPT-6.2 Sol High for model and animation work and Extra High for code implementation.** For mixed items, split asset authoring and code implementation into phases using their respective settings. Keep independent reviews on Medium. Use a fresh Codex context for each item, with its scope, dependencies, known evidence and acceptance checks. Hand over narrow diffs and exact paths. Keep one source writer at a time and one canonical checkout per machine. Use independent agents only where work does not overlap.
2. **After every item, run a separate Sol 6.2 Medium code audit.** Use a fresh reviewer context and the exact diff or commit. Review correctness, idiomatic Rust, regressions and whether any new tests protect current behavior. For research, documentation or map-only items, review the actual deliverable and confirm there were no unintended code changes; do not invent a test suite. Add actionable findings to the **next runnable queue item** with the affected paths and the required check. If a finding blocks acceptance, keep the affected issue open until fixed and verified. If there is no next item, append a short follow-up.
3. **Mark off completed work on GitHub.** After focused validation and independent review, commit and verify the push to `0.14.0-dev`. Check off the queue item in this file, update the corresponding GitHub issue checklist and close the issue as completed only when its applicable scope is finished. Do not close a multi-item issue from a partial pass or treat an unverified fix as complete. For items without a linked issue, the GitHub queue file is the record; do not create a ticket just to close it.
4. **Purge task temp files immediately after closeout, including failed or canceled runs.** Remove disposable bakes, caches, staging directories, logs and generated scratch files from the machine where they were made. Run `cargo clean` on the exact task-owned, idle target/build directories once deliverables are out of them. No archives, duplicate caches or recovery indexes for reproducible output. Preserve source work, requested deliverables and only the exact inputs an unfinished dependent item still needs; purge those temporary inputs after that dependency is done.
5. **Avoid rework.** Prefer compact editor-authored fixtures and narrow checks. Use the direct executable, not an `.app`, for Mac playtests. Author maps manually in the editor; the built-in compiler may export editor-saved maps. Keep required large bakes together behind their compiler fixes; move only a blocked large-map check into that pass, not the independent code work. If a reported bug cannot be reproduced after a bounded check, record that outcome and keep moving. Do not turn full Windows/Linux validation into a gate for this queue. No force pushes, merges to main, releases, routine writeups or new reference documents unless explicitly requested.

## Release blockers and compact checks

## Audio, HUD and environment work

### [GitHub #64: Improve lighting quality and smooth cast-shadow edges](https://github.com/csd113/Places/issues/64)
**Completed.** The final flashlight edge fix was verified at `4ac55501`, and GitHub #64 was closed as completed.

### In-game performance passes

Run these passes in order, then continue with items 71 and 72. Measure live gameplay with matched native routes and settings, verify any fixes, and run an independent Sol 6.2 Medium review of each final diff.

1. Audit and fix renderer performance. **Completed.** The HUD and final surface copy share one submission.
2. Audit and fix runtime lighting performance. **Audit complete.** The depth-only flashlight trial worsened p95 frame time in every pair in both lit scenes. The character-probe trial removed about 4,464 slot visits and lowered the Shelves character-lighting median from 0.430 to 0.405 ms. Gallery FPS fell in all four pairs. Neither trial landed.
3. Audit and fix materials performance. **Completed.** Reflection-mode updates now visit only eligible world materials. In Model Zoo, visits fell from 218 to 26 per frame with 96 fewer initial uniform writes. Matched native runs found no repeatable gameplay regression, and Model Zoo, Gallery and Shelves captures matched pixel for pixel. The bind-group trial removed 988 live groups and was rejected after Model Zoo p99 rose in all four pairs. Native frost endpoints remain unverified.

### 72. Add an adjustable-chimney range hood to Home

**Completed.** Home has a range hood with a separate Chimney control. Native editor save/reopen and compiled Mac play verified ceiling contact at 2.5 m and 3.0 m without resizing the canopy or duct width.

## Closed experiment: editor automation API

**Failed and closed.** The Windows shop-light preflight at GPT‑6.2 Sol High produced identical edits and one-step Undo/Redo, but the paired API used 684,406 whole-task tokens versus 308,293 for Desktop Computer Use. The optimized rerun measured the Desktop arm at 306,802 tokens. Its API attempt ended before pairing or editing and spent 422,346 tokens, so it did not yield a valid optimized pair. No formal cohort ran. The API and its planned follow-ups are retired; native editor workflows remain supported.

## Research only

### Follow-up: Rust 1.100 feature review
**Research only.** Verify the exact Rust 1.100 stability and platform/toolchain requirements for the never type (`!`), allocator-aware collections (`Allocator`, `Vec`, `Box`), and the proposed `core::mem::DropGuard` helper against official release notes and API stability attributes. Check the latest Places toolchain pin and only recommend APIs actually usable on it. Identify concrete call sites, compare existing patterns, and explain what to adopt, defer, or skip. Favor simplification for impossible branches and cleanup paths. For custom allocation, identify measured allocation pressure and assess ownership, failure behavior, portability, and maintenance before recommending a prototype. Do not refactor, change the Rust pin, add dependencies or start a rollout from this review.

## Metal lighting bake parity with Vulkan

Complete this immediately after the reviewed RTX merge and GPU-first preference, before Zombie Horde. Use the published Vulkan bake as the benchmark for GPU stages, Full and Medium reflection presets, and the editor GPU preference. Use the same shared CPU setup and report the actual native backend and any fallback.

Build fresh packages on Mac from representative editor-authored fixtures. Verify Static and Full loading, compare matching in-game captures and GPU stage receipts, and run one final regression of the exact implementation on the Razer.

## [Zombie Horde map maker · GitHub #61](https://github.com/csd113/Places/issues/61)

Run after Metal parity and before Multiplayer Wave. Give each checkpoint one focused implementation pass and an independent Sol 6.2 Medium review of its exact diff. Verify the combined item on the Mac through the native editor and game.

- [x] Add the opt-in mode, defaults, round settings validation, and source round-trip. Published through `cbaa92c6`. The native Basic editor verified Preview, Apply, and Undo.
- [x] Add Basic authoring for exterior spawns linked to designated empty window cutouts. The native Mac test verified the viewport link, wrong-side rejection, Undo/Redo, save and reopen, Quick Test, and Final Build.
- [x] Add authored board slots, zombie blocking, and loose pickup-able boards that reuse the prop systems.
- [x] Add zombie approach, board removal, clamber and landing, one reservation per window, and a return to attacking if repair closes the gap before commitment.
- [x] Add inside-only snap preview and atomic repair with the same loose board. Reject invalid attempts without consuming or duplicating it.
- [x] Add the round controller, per-round spawn total, and authored speed and health progression and caps.
- [x] Give the main asset dock and contextual chooser explicit Place, Apply and Replace actions for props, materials, fixtures and doors. Keep browsing separate from authored changes and placement drafts. Show targets and prerequisites, verify Undo, and check the [editor guide](docs/EDITOR.md) matches the controls.
- [x] Clarify what Test, Final Build and complete Export produce. Show field errors near their controls, retain actionable build errors, and report any partial saves accurately. Verify cancellation and package preservation.
- [x] Show full names and numeric values for selected or focused tiles and inspector fields. Verify keyboard and pointer access in narrow windows and at scaled UI sizes. Preserve typography and keyboard navigation outside the affected controls.
- [x] Move the workspace Basic and Advanced switch to one consistently visible location. Preserve both modes and the inspector’s own disclosure.
- [x] Author one small test scene in the native editor with both a barricaded entry and an ordinary window. Verify save, reopen, Quick Test, export and play, including repair, concurrent entry, round limits and caps, and reset. Independent review verified the Mac evidence for six rounds with two defeats each, capped speed and health, and a clean retry with all three boards back in place.
- [x] Add personal Zombie Horde kill points and point-priced ammo, healing, and friendly robot switches in Game Modes > Zombie Horde > Economy. The native Mac editor verified save, reopen, Quick Test, Final Build, and complete export. The exported game verified direct and companion defeats, all three purchases, refusals without charge, and a death retry with a fresh balance and another robot purchase in the same process.
- [x] Verify two-player LAN Horde on the Mac. Two native processes shared zombie IDs, barricade state, round progression, and reset. Each player's own defeat earned 125 points. Ammo and healing worked for their buyers and repeat use kept balances unchanged. The guest deployed the shared robot for 45 points. The guest observed the host remount the same loose board, and reset restored all three boards and both balances. A fresh guest process rejoined the ongoing run.

## Multiplayer before demo captures

### Multiplayer Wave

Add a rebindable Wave action in Controls with an unused default binding. Play the standard `wave` clip (`Waving_Both_Arms`) once per press during active gameplay, with text entry and menus taking priority. On native Mac and Razer in the same LAN session, verify that the host and guest can each see the other player's wave on the actual player model. Check that a wave only appears within the current map and that linked travel and reconnect clear any prior wave without preventing new ones.

## Documentation and standalone showcase

### 32. [GitHub #43: Technical architecture and API documentation](https://github.com/csd113/Places/issues/43)
**Deferred.** Leave GitHub #43 open. The issue explicitly requests documentation, but the newer standing direction is **no routine task reports or reference sheets**. Reconcile that before writing. Cover current engine/game/editor/compiler responsibilities, shared ownership and important data contracts, and the real editor → compiler → package → player path. Verify links/examples against current code and prefer concise maintained content to copying the issue’s historical multi-document scope verbatim. This isn’t an architecture rewrite.

## Not in this queue

- GitHub #27–#31 are already closed as completed. Do not reopen, replay their old checklists or restore their work as separate tasks. Only overlapping checks independently required by an active issue still apply.
- GitHub #44 and #36 are closed as not planned. The separate Windows RTX study (#57), source-split recommendations (#56), and other unselected future features remain out of scope.
- Published PocketCHIP and zombie texture work, the completed FPS/compiler rounds, test-pruning recommendations and prior Mac/Razer cleanup are not new tasks. GitHub #50/#51 are furniture issues, not the internal NPC findings with the same numbers. Nothing here starts or resumes a run.
