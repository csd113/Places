# Agent Notes

## Repository Work and Cleanup

Use the authorized GitHub branch as the source of truth for published Places code.
Before editing, confirm the repository root, authorized branch and revision, Git
status, and applicable instructions. Preserve unrelated edits and keep the diff
focused. Do not commit disposable generated files or create routine task reports
or reference documents unless requested.

- Prefer the canonical checkout. Use a separate clone, worktree, or output root
  only when the task requires isolation. Before building, resolve Cargo's target
  and intermediate build directories from configuration, options and environment.
  Use one explicit, task-owned scratch root for both, separate from global Cargo
  home, shared build directories and user or editor data. Check free space before
  large builds and monitor growth during long runs.
- Run focused validation and the applicable project checks. For documentation or
  instruction-only changes, check the diff and Markdown structure without a Cargo
  build. Report checks run and why any applicable check was skipped.
- After success, failure, or cancellation, verify that processes using the outputs
  have stopped. Preserve named deliverables, original data and uncommitted work.
  Use `cargo clean` with the matching configuration and environment only for
  verified idle, unshared task outputs. Preview ambiguous cleanup with
  `cargo clean --dry-run --verbose`. Remove only exact disposable paths within the
  authorized scope. Do not use broad globs, delete live or unique data, empty
  Trash, or keep backups of reproducible output.
- Retire temporary checkouts through Git only when authorized. Preserve unique
  edits, refs and stashes. Confirm that remaining checkouts do not depend on an
  object-store alternate before removing it. Verify the final diff and report
  what was removed or blocked. For substantial cleanup, report measured free
  space before and after.

## Technical Documentation

Maintain the technical guides with the code they describe: `docs/ARCHITECTURE.md`
(overview and subsystem links), `docs/ENGINE.md`, `docs/GAME.md`,
`docs/EDITOR.md` and `docs/MAP_COMPILER.md`. When a change alters subsystem
ownership, dependency direction, a public or relevant internal API, a CLI
contract, an authored schema, package data or versioning, update the matching
guide and the architecture index in the same change. Verify links, anchors,
command names/arguments and platform notes against the current implementation.
Keep guides explanatory and current rather than adding historical reports.

## Source Subsystem Ownership

Keep feature policy, algorithms and state in the relevant source subsystem.
Extend an existing owner when it fits, or give a genuinely new subsystem a
clear name. Keep game, editor, compiler and renderer integrations thin where
they orchestrate, pass data, or satisfy platform and GPU contracts. Do not
duplicate policy or move unrelated code just because it calls the feature.
Follow the documented dependency direction.

## Engine Work and Private Prototype Maps

Places is a game engine. Existing prototype and demo levels used for feature
validation, including The Long Way Home: Below and Performance Lab, are private
test maps for Connor. They are not the game, the release lineup, or material to
publish or bundle. Keep them private unless Connor explicitly selects a map or
capture for public use.

For engine bugs, features, and performance issues, fix the shared subsystem so
arbitrary compatible maps benefit. Do not special-case map names or room IDs,
edit a prototype to hide an engine defect, or lower its visual quality to pass
a performance check. Use prototypes as repro and validation workloads; keep
inputs matched and check another representative workload where practical.
Only make map-specific edits when explicitly asked for map-authoring work.
Carry this distinction into task briefs, issue scopes, and release planning.

## Map and Environment Authoring

All future level builds made by Codex must use the game's actual in-game editor.
Create, edit, validate, save, and build/export levels through that editor. Do not
manually edit level files or generate or patch them with scripts, code, or other
external tools. Do not bypass editor validation to create geometry or settings
that the editor would reject. If the editor cannot perform a required operation,
report the limitation instead of editing the level files directly.

Before creating or substantially modifying any map, level file, or map asset
(texture, material, decal, prop, or light placement), read
`docs/MAP_AUTHORING_GUIDE.md`. It is the canonical reference for the currently
implemented level format, asset catalog, materials, textures, props, lighting
and validation. Do not author maps from memory or from design documents alone.

## Asset Specification

Before creating, replacing, resizing or converting any visual asset
(texture, decal, fixture face, normal map, emissive mask, model texture,
thumbnail or icon), read `docs/ASSET_SPECIFICATION.md`. It is the canonical
specification for asset classes, required aspect ratios, preferred source
resolutions, alpha and tiling contracts, orientation, and file location.

Preserve every mandatory part of an asset's contract (aspect ratio, UV
layout, orientation, alpha behaviour). Do not infer an asset's contract from
its current PNG dimensions. If an asset class is not covered, inspect the
implementation and update the specification before introducing the asset.

## Texture Asset Policy

All textures used by the project must exist as real `.png` files in the
appropriate repository asset directory under `assets/`; source code
loads and references those files. This is a repository-wide requirement:

- Texture assets may be created ahead of time or sourced appropriately,
  but the resulting PNG files must be committed to the repository in the
  correct asset location.
- Do not generate texture imagery procedurally from Rust, Python,
  shaders, embedded pixel arrays, drawing commands, or any other source
  code at runtime.
- Do not recreate a texture on demand when the application starts or
  when a level loads; load the corresponding PNG asset instead.
- When adding a new textured surface, fixture, decal, sign, material, or
  similar visual asset, create or add its PNG texture first and
  reference that asset from the implementation.
- Existing procedural/code-generated textures encountered during
  relevant work should be migrated to proper PNG assets where practical
  rather than extending the procedural approach.
- 3D model geometry is not affected by this rule, but textures and
  material images used by those models should still be stored as normal
  asset files where applicable.

## Model Shadow Authoring

Before adding or replacing a prop, character or generated door model, read
`docs/assets/SHADOWS.md`. Preserve the ordinary-lighting default, limit fixed
character attenuation to reviewed interior cavities, and validate grounding
separately from self-shadowing. Revalidate model-specific cavity data after a
GLB/rig replacement; vertex-count equality is not proof that its mapping is safe.

## Linting Standards (Clippy)

This project enforces a strict Clippy configuration, declared in
Cargo.toml under [lints.clippy] (or [workspace.lints.clippy] for the
workspace root). See that file for the authoritative, current list —
do not duplicate it here, just follow it.

Before considering any coding task complete, you must:
1. Run `cargo clippy --workspace --all-targets --all-features -- -D warnings`
   and confirm it exits with status 0.
2. Run `cargo build --locked --release --workspace --all-features` and confirm
   the production executables build successfully.
3. When adding or changing Rust tests, run `cargo test --workspace` as well.

Rules for fixing lint violations:
- Fix the root cause (proper Result/Option handling, checked/saturating
  arithmetic, TryFrom casts, Box on oversized enum variants, references
  instead of needless clones) rather than suppressing the lint.
- Do not silence a lint with #[allow(clippy::...)] as a first resort.
  Only use it for a genuine false positive at that specific call site,
  scoped as narrowly as possible, with a one-line comment explaining why
  it's safe.
- Never add a blanket #![allow(clippy::all)] / #![allow(clippy::pedantic)]
  at the crate root, and never lower a lint's configured level in
  Cargo.toml to make a failure go away.
- New code must be clean against this lint set from the start.
- If a fix needs a larger refactor than the current task justifies, leave
  a `// TODO(clippy):` comment explaining what's deferred, but the build
  must still pass -D warnings via a real fix or a justified narrow allow.

## Test Value and Cost

A reference is not evidence that a file is needed. Keep a test or fixture only
if it protects a specific, meaningful behavior that current Places still
supports. A test that only checks an obsolete file exists or exercises a
retired tool does not justify keeping either. During authorized cleanup,
remove the obsolete test, file, and their exclusive helpers or fixtures
together. Do not remove checks that protect current behavior just because the
game does not load their fixtures.

Every future test must demonstrate essential, concrete regression value: name
the behavior or bug it protects, its unique value beyond existing coverage, and
its proportional runtime and resource cost before adding or expanding it.
Use the narrowest suitable deterministic fixture. Do not add tests that mirror
implementation details, duplicate broad coverage, or inflate test counts without
improving confidence in the game.

Compilation, default Rust tests and automatic CI must not depend on baking a full
shipped map. Full-map builds, native visual checks and performance campaigns belong
in explicit developer tooling, outside the Rust test suite. Preserve meaningful
format, security, numerical-boundary and regression checks with small fixtures.
Rust tests must live under the owning `src/engine/tests/`, `src/game/tests/`,
`src/editor/tests/` or `src/map_compiler/tests/` folder. Wire them into the owning
module with `#[cfg(test)] mod tests;` and a `tests/mod.rs` (or an explicit
`#[path = "tests/..."]` declaration) so Cargo actually discovers them; merely
placing a file under `src/` does not register a test. Do not create an editor
module or scaffolding until editor work is authorized. Keep test-only helpers
and fixtures with their owner. Production validation, security checks and useful
developer diagnostics remain production code.

Prune redundant or costly tests instead of hiding them behind ignore markers or
feature flags. Ordinary CI must never require full map baking. Test maintenance
must leave practical time to run and visually inspect the game.

## Performance Evidence

All FPS performance comparisons must disable V-sync and every frame limiter,
record the actual presentation mode and physical drawable size, and verify that
display pacing is not capping the result. A run plateauing at refresh rate even
after requesting Immediate mode is inconclusive for throughput gains; label it
accordingly. Requested settings alone do not establish an uncapped measurement.
