# Places 0.14.0

[Download the prerelease and both demos](https://github.com/csd113/Places/releases/tag/v0.14.0).

- Add hosted application builds for macOS arm64 and Windows x64. Download Dead Shift and The Long View individually or together in the demos ZIP.
- Use Vulkan for the Windows player, editor viewport and compiler reflection capture. Normal rendering does not require ray queries.
- Add optional per-map Visual Style and Texture Filtering locks, including explicit Standard. Unlocked fields keep using each player's saved setting; leaving the map restores it.
- Add opt-in player and NPC health, a map-granted crowbar and a configurable player mannequin. Death on health-enabled maps uses the existing ragdoll solver and keeps the camera at the physical head. Existing maps keep health and the tool disabled by default.
- Add the encounter lab with authored spawn zones and an optional robot companion. Improve editor build and import handling, package dependency tracking, prop release, and NPC pursuit and obstruction recovery.

## Research

Unshipped research findings from #45–#47 are consolidated in the
[0.14.0 staging notes](CHANGELOG_NOTES.md). They are not shipped features.

[Changelog](../../CHANGELOG.md)
