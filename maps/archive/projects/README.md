# Archived Places maps and projects

The [historical levels ZIP](../levels/historical-levels.zip) contains retired
standalone JSON maps and recovered historical revisions. It preserves the original
level-family directories and filenames, including version and commit identifiers.

Each project ZIP preserves the complete editable folder, including its manifest,
levels, and any Luau files, thumbnails or original documentation.

| Project | Archive |
| --- | --- |
| Closing Time | [closing-time.zip](closing-time.zip) |
| One Guest Too Many | [one-guest-too-many.zip](one-guest-too-many.zip) |
| The Shape of an Exit | [shape-of-an-exit.zip](shape-of-an-exit.zip) |
| After Hours: Rooms Beyond | [untitled-1792640069720.zip](untitled-1792640069720.zip) |
| Relay Annex | [relay-annex.zip](relay-annex.zip) |
| The Backrooms | [backrooms.zip](backrooms.zip) |
| Utility and HVAC Kit Showcase | [hvac-utility-showcase.zip](hvac-utility-showcase.zip) |
| Editor guide example | [editor-guide-example.zip](editor-guide-example.zip) |
| Places menu scene | [menu.zip](menu.zip) |
| Pre-0.15.0 developer test projects (12) | [pre-0.15.0-test-projects.zip](pre-0.15.0-test-projects.zip) |

These are editable source archives, not playable packages or release inputs.
The active [release inventory](../../../release/release-projects.json) and
shared `assets/` library are unchanged. A project may need shared models,
textures, audio, or a compatible editor version to reopen.

## Recover an editable working copy

From the repository root, check the archives with
`shasum -a 256 -c maps/archive/projects/SHA256SUMS`. Extract the relevant ZIP
to a new folder. For example:

```sh
restore=$(mktemp -d) || exit 1
unzip maps/archive/projects/closing-time.zip -d "$restore"
target/release/places-editor compile check-project "$restore/closing-time" \
  --asset-root "$PWD/assets"
PLACES_ASSET_ROOT="$PWD/assets" target/release/places-editor "$restore/closing-time"
```

Keep the extracted project folder together so level IDs and relative paths
continue to work. Open the source directly in Places Editor. To restore a
project to release rotation, first extract it into the maintained project
location and explicitly update the release inventory and archive exclusions.

## Historical developer test projects

The single [pre-0.15.0 test project archive](pre-0.15.0-test-projects.zip)
preserves the full editable folders for these twelve older developer maps:

- `celestial-placement`
- `elevator-lab`
- `elevator-links`
- `encounter-lab`
- `janitor-supplies`
- `lan-backrooms`
- `mannequin-appearances`
- `mannequin-r2-review`
- `movement-gym`
- `performance-lab`
- `ragdoll-lab`
- `shadow-only-review`

These are preserved for historical reference, not current playtesting or
release input. For new feature validation, author a fresh version-specific
project using the current native editor (0.15.0 tracked in
[#157](https://github.com/csd113/Places/issues/157)). Existing explicit
automated fixtures under `tests/fixtures/` remain unchanged and are not
replacements for the version-specific native playtest project.
