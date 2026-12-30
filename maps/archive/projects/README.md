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

## Development/review spaces retained

None of the ten current spaces is demonstrably obsolete. Each has distinct
editable input or an active diagnostic use, so none was discarded. They stay
outside the release inventory. Routine CI works without full-map builds.

| Folder under `projects/` | Current purpose and reference |
| --- | --- |
| `celestial-placement` | West/east sun and moon direction/shadow controls; [map guide](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/MAP_AUTHORING_GUIDE.md), 0.13.0 native acceptance. |
| `elevator-lab` | Fixed vertical landings, cargo/checkpoint travel and rollback. |
| `elevator-links` | Place/link, same-height and cross-level travel, door safety and NPC/held-item custody. |
| `janitor-supplies` | Static 15-model preview and portable-physics closet. |
| `mannequin-appearances` | Five appearance presets, spawn templates, animation and ragdoll comparison; current [map guide](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/MAP_AUTHORING_GUIDE.md). |
| `mannequin-r2-review` | Ordered 19-clip playback plus door/carry/chair sequences, sockets and locomotion speeds; [asset specification](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/ASSET_SPECIFICATION.md). |
| `movement-gym` | Stairs, slopes, step thresholds, acceleration and blocked unduck; [map guide](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/MAP_AUTHORING_GUIDE.md). |
| `performance-lab` | Bounded contact groups, actor/spawn/lifetime load and repeatable timing views; 0.13.1 acceptance. |
| `ragdoll-lab` | Wall/stair/prop contacts, eight-ragdoll stress, socket release and lifecycle/reset; [scripting guide](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/SCRIPTING.md). |
| `shadow-only-review` | Hidden/visible placed and spawned shadows, >24 m range, occlusion, mirror and interaction controls. |

CI and source tests primarily use the smaller `tests/fixtures/` controls; those
fixtures and all ten projects are outside release discovery.
