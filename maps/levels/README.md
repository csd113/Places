# Maintained map distributions

`lineup.txt` is the explicit distribution allowlist. The environment collection
has one editable project, `maps/projects/environments/`, and one generated package,
`assets/levels/environments.placesmap`. Its entry map is the Central Hub.
Elevators connect all eight environments and each has a return ride.

| Project level ID | Environment |
| --- | --- |
| `hub` | Central Hub |
| `home` | Home / Quiet Rooms |
| `pool` | Pool / Still Water |
| `office` | Office / After Hours |
| `lantern_hollow` | Lantern Hollow |
| `winter` | Winter / Snow & Shelter |
| `beach` | Beach / Beyond the Shore |
| `aero` | Frutiger Aero |
| `arcade` | Cosmic Lanes & Arcade |

The project manifest, level JSON and Luau modules are maintained editor sources.
Edit them through the native editor and preserve per-placement diagnostic
intent. The retired environment generators do not own the collection. Places Demo, Model Zoo, and older standalone level revisions are stored in the
[historical levels ZIP](../archive/levels/historical-levels.zip). The broader
[collection inventory](../../release/release-projects.json) includes Beam and
The Long Way Home. Official demo selection is separate from both lists.
Complete editable project ZIPs live in
[`maps/archive/projects/`](../archive/projects/README.md). Development controls stay
outside release discovery; their retained purposes are documented there too.

In the editor, open the project and use **Project/Export → Export complete project**
to prepare an updated distribution. The export retains every sub-map, declared
script, thumbnail and exact editable source. Format 3 members share one prepared
world across lighting tiers. Re-export older projects in the editor. To check
an export, validate its installed assets and verify every project member.

```sh
./target/release/places-editor compile validate assets/levels/environments.placesmap --asset-root assets
./target/release/places-editor compile verify-project maps/projects/environments \
  --package assets/levels/environments.placesmap --asset-root assets --require-current
PLACES_LEVEL=hub ./target/release/places
```

The [retirement handoff](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.12.0.md#environment-collection-0120-retirement)
lists all eight superseded standalone IDs and the preserved recovery material.

To check the same editor-saved inputs through the headless compiler, use
a new destination. Verify the Office member and the complete project
against that same file.

```sh
work=$(mktemp -d) || exit 1
out="$work/environments.placesmap"
./target/release/places-editor compile export-project maps/projects/environments \
  --out "$out" --asset-root assets --workers 8
./target/release/places-editor compile verify maps/projects/environments --level office \
  --package "$out" --asset-root assets --require-current
./target/release/places-editor compile verify-project maps/projects/environments \
  --package "$out" --asset-root assets --require-current
```

The player discovers compiled packages in `assets/levels/`; user imports live
in the writable state root's `levels/`. JSON is authoring input. All `.placesmap`
output is ignored by Git. [Regression fixtures](../../tests/fixtures/levels/README.md)
retain focused movement, geometry, entity, lighting and capacity controls outside
the distribution. Ordinary CI requires no full-map build.
