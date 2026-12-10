# 0.14.0 staging notes

Temporary release-note and provenance staging. Fold durable release-facing items
into `CHANGELOG.md` and the 0.14.0 summary, then remove this file.

## Unshipped research

These are source-review findings, not shipped features. The full citations were
in the retired issue notes and remain in Git history. No prototype, native
validation, or performance measurement was run.

### Animation layering and masks (#45)

- Keep the current clip transitions and gameplay ownership as the baseline.
  Tall Guest already layers authored inspection onto locomotion; the companion
  mannequin uses separate full-body crowbar clips for gait and swing.
- If separately approved, prototype a small Places-native overlay. Borrow the
  separation of pose composition from playback, not a general animation graph,
  editor, or Bevy dependency.
- Start with ordinary local-space interpolation of addressed channels. Defer
  additive layering until a real use needs neutral-pose deltas, defined
  composition order, and a scale policy.
- Resolve reviewed node names or full paths to rig indices on load. Reject
  missing or ambiguous required nodes, protected movement roots, and invalid
  bindings up front. Keep the live base for unkeyed overlay channels and leave
  morphs alone in the first experiment.
- The engine layer should consume samples and weights while gameplay keeps root
  motion, collision, tracking, procedural corrections, and effects. An
  interrupted overlay fades from its current contribution without restarting
  the gait or duplicating accepted effects.
- Validate the 37-joint mannequin tool-on-gait case (including socket and
  interruption parity) and the 127-joint Tall Guest inspection case (including
  composed socket transforms and clearance rollback). Advance only if one
  evaluator replaces the hard-coded Tall Guest composition and avoids a
  bespoke mannequin path without schema, tooling, or dependency changes.
- Performance is unmeasured. Isolate sampling, pose allocations,
  skinning/upload work, and memory at representative and stress actor counts.

### Safe editor asset refresh (#46)

- Keep the current reopen/reprepare workflow as the baseline. If separately
  approved, prototype one manual PNG refresh; do not add a filesystem watcher.
- A failed replacement must not displace a usable view. Capture one bounded
  immutable byte buffer per candidate, validate it, stage beside the resident
  scene, and commit ready bindings and view state together. Keep the last
  committed valid view and committed picking state on rejection.
- Today's preview requests are triggered by editor actions, not by saving an
  asset file. Model/appearance inputs use SHA-256; ordinary catalog PNGs use
  logical ID plus an encoded-byte hash. The picker caches previews and errors
  until restart. A latest request is not a disk snapshot, and a failed
  same-document preparation does not roll back edits, history, or selection.
- A bad albedo or mask can resolve to a diagnostic material, a bad fixture sheet
  to an untextured face, and a bad model to a fallback or omission. Those are
  not necessarily rejected candidates, so they need explicit candidate
  validation rather than relying on existing fallbacks.
- The approved experiment gate uses one ordinary Inspect-mode wall albedo in an
  isolated development asset root. Test no-op refresh, rapid valid A/B,
  valid-then-corrupt, recovery, in-place and rename saves, locked/missing files,
  and scene switch/close during work. Verify no mixed-revision flashes, usable
  selection/undo/dirty state on rejection, bounded resources, and stable memory.
  Compare with today's reopen and reprepare on native Mac and Windows.
- Expansion to watchers, multi-file assets, GLBs, materials, fixtures, decals, or
  sky inputs is a separate decision. Performance is unmeasured.

### ECS scheduling (#47)

- Keep the current ordered loop for 0.14.0. Borrow the discipline of declaring
  reads, writes, and commit points; do not add an executor or ECS dependency.
  Later agents observe earlier agents' accepted movement, so batching whole
  actor updates together would change gameplay.
- The only smaller batch worth profiling first is the pre-script visibility
  probe set. Its outputs are independent, but the current collision index
  mutates shared stamps and scratch through `Cell`/`RefCell`.
- If that phase is hot, prototype separating immutable index data from private
  traversal scratch, using coarse contiguous chunks on the existing pool,
  bounded reusable scratch per chunk, and one result slot per actor. Keep small
  batches inline; join within the same frame and commit membership in input
  order before callbacks. Workers must not write entities, dispatch actions,
  call APIs, or hold scene leases past the join.
- Drop the prototype if local scratch memory, contention, or join time erases
  the gain. A general dependency scheduler and standalone `bevy_ecs` are
  rejected for this scope.
- Profile gate: Home, Pool, Performance Lab, and Long Way Home; verified active
  counts within the existing character and spawn caps; release binaries on the
  M2 Pro Mac/Metal and a Windows x64/DX12 comparison if available; actual
  presentation mode and drawable size recorded with V-sync and every limiter
  disabled. A refresh-capped plateau is inconclusive for presented FPS.
  Performance is unmeasured.

## Historical source receipts

These receipts were retired after their durable facts were recorded here. The
current authoring manifest remains at
`assets/references/backrooms/phase6/manifest.json`.

### Hollow-metal exit door gate

- Status: PASS at baseline commit
  `624e4da8273200e7c5b843c106208a5afa7c1a68`.
- Single door GLB: `1982688f4cfc7e688f27c506c00411134a0993fa7d5a99d25532bae472f2ab48`,
  72,372 bytes.
- Double door GLB: `d61ac7660d1059ee9f21ac89fdb8106830c8145e4646c7ae2ef311ea831a9c0a`,
  115,324 bytes.
- Shared embedded texture: `d5414c201a66237fea86876bd38b4c4da8ecbca5a291757efd226ee97ad13c6d`,
  9,474 bytes, 256×256.
- Passed gates included container/profile limits, the 6,000-triangle engine
  ceiling and 1,500-triangle art budget, primitive/material/image/vertex caps,
  opaque embedded-PNG parity, outward normals, fitted UVs, closed stock, stable
  node identities, floor contact, 281-sample upright clip and closer-link
  checks, fixed hinge origins, and exact 90-degree mirrored leaves.
- Not performed: Places importer execution, native interaction/collision,
  editor placement, runtime lighting/floor grounding/self-shadow/reflections,
  and Windows validation.

### Backrooms utility and HVAC source archive

- Source archive: `Places_0.13.1_Final_Editable_Sources.zip`,
  `7af21156eae3bddc850f1c531641b9fea24993eb56c6106a326af1d7bb50b970`,
  5,479,252 bytes, 38 preserved source files.
- Runtime receipt blob: `59ea73b287746b136a2e0d2f6fb73a04030be2cb`.
- QA receipt blob: `033e2d68cfeeb540f12f27b2bb556c16bf16919e`.
- The retired manifest listed 27 retained source/texture files plus 9 workflow
  and 2 QA files that were not part of this checkout. The 27 retained files were
  re-hashed against the recorded sizes and SHA-256 values with no mismatches;
  per-file runtime hashes also remain in `manifest.json`.
- The transfer did not change a branch or ref. QA blobs were review-only and
  were not staged into game assets. The retired manifest remains in Git history
  if its per-file Git blob IDs are needed.

## Editable source placement

The following unique Blender/GIMP masters were moved out of the ignored
`local/` delivery tree after an exact SHA-256 match. They are authoring sources,
not runtime assets; both packagers exclude `.blend` and `.xcf` files.

| Path | SHA-256 |
| --- | --- |
| `assets/environments/home/props/ceiling_fan.blend` | `11d777574fa4fadb7783df3474f7de54c5af80eb4100b86d5faac9427eaaa6c1` |
| `assets/environments/home/props/ceiling_fan.xcf` | `32c7d3135d2f2df1e271319d1371759cee6879dc7072484df5f339015f2eaff7` |
| `assets/environments/home/props/kitchen_bin.blend` | `6a980735de85754d2b90a7ae877e4cb6d154185dd045669ad64b29683935f872` |
| `assets/environments/office/props/office_photocopier.blend` | `54de76e011ff873ea8483a1182bd649fde96e4e441f9e5b2e2f829e3e69b8f89` |
| `assets/environments/office/props/office_photocopier.xcf` | `b6597ee8beaf2cf1aad983f103f02fd6efb290aa32876a46435e1e0bde6a679d` |
| `assets/environments/office/props/office_wastebasket.blend` | `51875b3abed9e8f09ea76ad02e9ad97acdbfd6d6217ac72cc909e744bfe0a349` |
| `assets/environments/mall/props/advertising_lightbox.xcf` | `f2eaf860f349c83b51a774674505b1ae6a2be045bf3343f8b4248d349386d267` |
| `assets/environments/mall/props/clothing_rack.xcf` | `67e731da30abc7a3411eac91ee2077e57e0b16e9539f19741ca3853e5e978290` |
| `assets/environments/mall/props/print_directory_kiosk.xcf` | `378b888a254841a3b1f18f3f24ec305eac0292703cc273652b04735dc734e427` |
| `assets/environments/mall/props/retail_island_kiosk.xcf` | `f87f8683701de81c7002cbe36f49c502322cfdb6ed534af178dad52fbc9cc060` |
| `assets/environments/mall/props/sale_sign_blowout.xcf` | `5fdd3cc01aa4a16314bef17c3f38ee9067511cd766f3db79131338e2c5c0768d` |
| `assets/environments/mall/props/sale_sign_final_markdown.xcf` | `47faeed5568cf62c57ff0fe99d279f83da63ff6339c59ef6879aa6480dd9f3cd` |
| `assets/environments/mall/props/sale_sign_weekend.xcf` | `653921ee1664262ab6bba679d72bccc9baac97815f56d6822ea5c7e1c477f298` |
| `assets/environments/mall/props/escalator.xcf` | `fa9232ab13fc88832c2acfbc2d215eca099a9fc0ab547b062528b1cc0fd73a5f` |
| `assets/environments/mall/props/security_shutter.xcf` | `a4185cfeaa01e51bc37d5291f0a0e5dc11497fb267168198303c9b102037a867` |
| `assets/environments/mall/props/crumpled_paper_ball.xcf` | `50172e552b9b8adb30d2d934918775793fed2501e7af0554cb139c3ef46fdf71` |
| `assets/environments/mall/props/crushed_cigarette_pack.xcf` | `c6520643c8927422440c18ba2369a0f4dd54f5efa8b5b99dfdd7928b152e7843` |
| `assets/environments/mall/props/food_court_tray.xcf` | `c3a4acf1fad4efa64b8c36d611d528e0e368eaa6cb98860fd2ff45351330c742` |
| `assets/environments/mall/props/metal_ashtray.xcf` | `5696534868512ad272af53565c4dd4bc7237594e3bc7c0fdf3a92a2292cee5e5` |
| `assets/environments/mall/props/moulded_clothes_hanger.xcf` | `bf8f1fffe0099a4edd4e08839c5c421739636452ed6c073d66ab70abf65300fb` |
| `assets/environments/mall/props/takeaway_coffee_cup.xcf` | `51bab5848320fff8a962dea4046a5cde5264ba94e62676ea1f23f00ca4f4d603` |

The maintenance concrete-formwork XCF remains at
`local/places-item25-maintenance-textures/concrete_formwork_source.xcf`
(`6a57e606eb16e5086104479acd67192ea683ba2cb4d0246f254e5b0bf35d626c`)
because its canonical authoring directory is still unconfirmed.
