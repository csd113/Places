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

Use **Places Editor 0.15.0** for all authoring. Preserve the project manifest,
level sources, Luau modules and placement decisions together. The
[collection inventory](../../release/release-projects.json) and `lineup.txt`
serve different purposes. Neither chooses the demos for a public release.

## Export and verify

For a development check, use a new project from the
[0.15.0 editor](../../docs/EDITOR.md), such as the
[Reading Room walkthrough](https://github.com/csd113/Places/wiki/Build-your-first-map).
Keep development exports separate from distribution files.

1. **Save Map** and run **Check**. Fix any reported source or link error.
2. Choose **Project/Export → Export complete project**. This includes each
   level, declared scripts, thumbnails and editable sources. Each format 3
   member shares one prepared world across lighting tiers.
3. In **Explore → Import file**, install the complete `.placesmap` and open
   the entry card. Check the intended route and any return links.
4. For strict verification, use the editor that prepared the export. Replace
   the example paths with those of the saved project and its package.

```sh
project="/path/to/reading_room"
package="/path/to/exports/Reading Room.placesmap"
./target/release/places-editor compile validate "$package" --asset-root "$PWD/assets"
./target/release/places-editor compile verify-project "$project" \
  --package "$package" --asset-root "$PWD/assets" --require-current
```

See [complete export and recovery](../../docs/MAP_COMPILER.md#complete-export-and-recovery)
for the integrated compiler's headless operations on saved sources.

The player discovers compiled packages in `assets/levels/`; user imports live
in the writable state root's `levels/`. JSON is authoring input. All `.placesmap`
output is ignored by Git. [Regression fixtures](../../tests/fixtures/levels/README.md)
retain focused movement, geometry, entity, lighting and capacity controls outside
the distribution. Ordinary CI requires no full-map build.
