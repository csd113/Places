# Places menu scene

The application-owned, non-playable scene has four depth layers: Office, Pool,
Home and Arcade. The Home closet belongs to its room. The camera is fixed at
`(0,1.6,4.7)`, yaw 0, pitch −5°, with a 55° vertical lens.

Seven complete events are shuffled as units, without repetition until the bag
is exhausted. A fresh entry receives a new seed; the previous last event is
avoided at the boundary. Settings do not reshuffle an active event. Internal
animation steps are not additional events, and there is no fixed ten-minute
padding. The cap remains 15 events.

1. Office parcel relay: the porter enters left, places the original parcel and
   leaves. A different collector enters right, retrieves it and leaves right.
2. Pool duck: an attendant releases the same carried duck into the water, walks
   along the dry deck, retrieves it at the opposite bank and exits the other door.
3. Home ghost chase: the folding closet opens, the visitor raises both arms in
   fear, turns and runs, pursued by a ghost. Cleanup follows both leaving view.
4. Arcade game: the player uses the cabinet, its actual practical light responds,
   and the player celebrates before leaving.
5. Blackout and roaches: longer irregular flickering, about one second of full
   darkness, then Arcade → Home → Pool → Office restoration. Eight existing
   cockroaches are staged during darkness before any restoration; they rapidly
   scatter along the floor below the camera and despawn only after leaving view.
6. Five Arcade balloons: varied heights, spacing, bob and entry times; the whole
   envelope clears the doors. All five despawn only after leaving the camera
   into the concealed opposite wing, so later entrances do not inherit traffic.
7. Vanishing bodies: the seven side doors open outward, one NPC enters from each,
   and all become true physics ragdolls. Irregular flickering leads to darkness;
   the runtime bodies are removed there, and flickering lights reveal an empty room.

The crowd is an explicit exception to sparse staging. Other events use only their
necessary cast. Waiting actors and reset items stay behind opaque wings. No
insect door choreography or visible lifetime timeout is used. Spawn groups and
runtime names bound the temporary cast; removal releases AI, render and ragdoll
ownership. The ordinary whole-bag reset occurs only after the scene is quiet.

Carry requests use the shared posed-contact path and keep the original item's
resource, scale and physical identity. Contact retains its initial world pose,
then continuously seats it in the authored palm transform during the lift. An
initial wrist-to-item gap is not retained permanently. The duck keeps its existing
water/buoyancy body through release, travel and recollection. Lua physical item
queries follow solver positions rather than stale authored placements.

The scene requires Full lighting for independent circuits. That presentation
belongs to the application menu; the player's saved gameplay preference remains
unchanged. Lighting changes use actual supported circuits. The main page retains
the committed font-atlas title and functional navigation, with no decorative
under-title or top-right text. Its existing shading uses continuous vertex alpha
instead of separate stepped strips.

Developer controls `PLACES_MENU_SEED` and `PLACES_MENU_FIRST=1..7` make runs
repeatable. Native recordings establish appearance and behavior; capture-free
VSync-off runs establish performance separately, with actual presentation mode
and drawable size recorded. Source implementation is not native acceptance.

Prepare the unchanged saved project in the native release editor, with its
matching map compiler beside it and native GPU support available. Open
`maps/projects/menu`, choose **Project > Export all levels + sources**, and export
to the absolute path for `local/menu.placesmap`. The editor prepares the
normal Static and Full variants. To verify the export independently:

```sh
places-map-compiler validate local/menu.placesmap --asset-root assets
places-map-compiler verify maps/projects/menu --level places_menu --package local/menu.placesmap --asset-root assets --require-current
```

For local packaging, pass `--menu-package local/menu.placesmap` to either host
packager. Both verify the staged copy against the final payload and current
source. There is no need to replace the tracked `assets/shared/menu/scene.bin`.
Cargo and ordinary tests do not bake this scene. It works without gameplay maps
or a source checkout and never appears as an Explore entry.


## Runtime storage migration (2026-10-24)

The actual `assets/shared/menu/scene.bin` was migrated losslessly from the preserved
17,025,419-byte runtime package to 15,558,745 bytes using supported compact
`places-map-compiler optimize-storage`, without rebaking. Binary ZIP transport uses
Zstd method 93, lightmaps use PLC1 revision 2, and cost-selected prop recipes remain
PPS1 revision 2. Full/Static decoded records, scripts, dependencies and original
build-input provenance are exact; native matched appearance and representative
events pass. See the single [docs/reports/release-0.13.0.md](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.13.0.md) report and its evidence index.

Runtime SHA-256 is `bbb7cb766b5962d3c2f09b9cade186012500e4fe8213ca2ee0d71b665e3c660d`.
Original source/preparation provenance is retained. Both original and migrated
packages report existing source/preparation staleness against the current project;
storage migration does not make `verify --require-current` pass or claim a fresh bake.


## Windows release preparation (2026-10-27)

The release compiler freshly prepared normal Static and Full lighting/probes
after the compiler fingerprint changed. Native integrity and
`verify --require-current` pass before publication to the application-owned
`assets/shared/menu/scene.bin`. This replaces the previously stale prepared
resource; no old lighting was reused. The earlier storage-migration account
above remains historical evidence.

Current runtime bytes: **16,420,340**. SHA-256:
`dc2e594527dde7789cc5d35bcf105abd3db0b92eb56b77af96f1e7c9d3b4da47`.
See the final Windows section of [docs/reports/release-0.13.0.md](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.13.0.md) for the compiler,
receipts, native acceptance, download inventory and preserved old resource.


## Native-editor rebuild (2026-11-09, before final lighting corrections)

The unchanged menu source was freshly rebuilt through the standalone native editor's visible **Final build** control using the revision-6 development compiler. Static/Full integrity and `verify --require-current` pass against canonical source. The installed resource is **16,839,785 bytes**, SHA-256 `56194e1f110e34401c60cafc89042d823e7bbe23fc8e52ee71c4264aab394312`.

A subsequent standalone player run verifies the installed menu, Full lighting, blackout and staged circuit restoration with actual native frames. This bounded check does not repeat all seven event reviews or establish uncapped FPS. See [the rebuild report](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/menu-rebuild-2026-11-09.md) for method, evidence and remaining demo release gates. Earlier hashes above are historical.


## Final compiler refresh (2026-11-09)

The accepted ceiling-emitter/contact-lighting corrections changed preparation identity. The unchanged source was refreshed with the final release compiler through its ordinary build command. The installed Static/Full resource is 16581895 bytes, SHA-256 `f04f72c6fa3431a7aa650bc10dff13388c067e280021277eac18a79eb1b5255a`; integrity, dependencies and current-source verification pass. Final packaged native acceptance is recorded in the release-closing report.
