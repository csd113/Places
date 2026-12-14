<p align="center">
  <img src="assets/shared/branding/places.png" alt="Places" width="180">
</p>

<h1 align="center">Places</h1>
<p align="center"><strong>Take a walk. Stay a while.</strong></p>

Places is an open-source sandbox game engine written in Rust. Build a space in
the native level editor, walk through it in first person, and invite friends
over your local network. Rapier handles physical objects, AI navigation guides
characters through the world, and sandboxed Luau scripts let you decide what
happens when someone opens a door or flips a switch.

[Download the 0.14.0 prerelease](https://github.com/csd113/Places/releases/tag/v0.14.0) · [Build from source](#build-0140-from-source)

## Play Places 0.14.0

Download **one** ZIP for your computer. Each includes the player, editor and
map compiler. Extract it and keep the files together.

| Platform | Download | Launch |
| --- | --- | --- |
| Windows x64 | [Windows ZIP](https://github.com/csd113/Places/releases/download/v0.14.0/Places-0.14.0-Windows.zip) | `Places/places.exe` |
| Apple silicon, macOS 15 or later | [Mac app](https://github.com/csd113/Places/releases/download/v0.14.0/Places-0.14.0-macOS-arm64.zip) | `Places.app` |
| Apple silicon, macOS 15 or later | [Mac portable ZIP](https://github.com/csd113/Places/releases/download/v0.14.0/Places-0.14.0-macOS-arm64-Portable.zip) | `Places/places` |

The Windows build is unsigned. Both Mac builds are ad-hoc signed and aren’t
notarized. Your system may block the first launch. The [release page](https://github.com/csd113/Places/releases/tag/v0.14.0)
includes SHA-256 checksums for the applications and demos.

### Try a demo

Download [both demos in one ZIP](https://github.com/csd113/Places/releases/download/v0.14.0/Places-0.14.0-Demos.zip)
or choose one map.

- [Dead Shift](https://github.com/csd113/Places/releases/download/v0.14.0/Dead-Shift.placesmap) — Survive waves of zombies with up to four players.
- [The Long View](https://github.com/csd113/Places/releases/download/v0.14.0/The-Long-View.placesmap) — Explore alone or with one other player.

In Places, choose **Explore → Import file**. Select the unopened demos ZIP or
a single `.placesmap`, then choose the map in **Explore**. These demos require
Places 0.14.0.

### Play together on a local network

Windows and Mac players can join the same game. Use 0.14.0 on every computer.

1. The host starts a map, presses **Esc** and chooses **Open Map to Local Multiplayer**.
2. Guests choose **Explore → Search for Local Games** and select the host.
3. If the map is missing, choose **Download and join**. Places saves it for the next visit.

## Videos

**0.14.0 showcase · 1:16**

Watch shadows stretch across a service corridor, light reflect off wet tile
and characters gesture in a shopping concourse.

https://github.com/user-attachments/assets/4793f9f8-823c-470e-a47f-b5aeb8f5b523

**Eight versions of Places · 1:37.5**

Compare footage from 0.7.0 through 0.14.0. The final sequence follows one
camera path through the same room in all eight versions.

https://github.com/user-attachments/assets/9f4c8d0a-1064-4158-bf8e-8af633bfee12

## What’s new in 0.14.0

- **LAN multiplayer.** Host up to three guests in Zombie Horde or one guest
  on other maps. Players on the same network can download missing maps
  directly from the host.
- **Game modes.** Give a map its own movement rules, optional health and
  encounters. In Zombie Horde, each player earns points and can
  spend them at switches placed by the map author.
- **Lighting and graphics.** Windows and doors now pick up light from
  the rooms on either side. Choose FXAA or SMAA to smooth edges.
  Maps can set a visual style and texture filtering without changing your
  saved preferences.
- **Physics and props.** Slide objects under tables and through gaps in
  railings. Carry a snow globe gently and it stays intact. Drop it hard enough
  and the glass breaks.
- **Level editing.** Preview rooms and stairs, snap walls to room edges and
  fit escalators between landings. Wire lights to a wall panel or furnish a
  concourse with signs, benches and kiosks.

See the [full changelog](CHANGELOG.md).

## Build 0.14.0 from source

The 0.14.0 desktop builds target macOS arm64 (Metal) and Windows x64 (Vulkan).
Ordinary play on Windows does not require ray queries. The repository pins
[Rust 1.100.1](rust-toolchain.toml). Install Git, rustup and the native
dependencies for your platform.

- **macOS** — Install the Xcode Command Line Tools and run
  `brew install sdl3 pkg-config`.
- **Windows** — Use the MSVC Rust toolchain and Visual Studio C++ build tools.
  Extract the SDL 3.4.22 Visual C++ development archive. Add its `lib/x64`
  folder to `LIB` for linking and `PATH` for running the executables. See the
  [Windows dependency setup](release/windows-deps.ps1) used in CI.

```sh
git clone --branch v0.14.0 https://github.com/csd113/Places.git
cd Places
cargo build --locked --release --workspace --all-features
```

By default, Cargo puts `places`, `places-editor` and `places-map-compiler` in
`target/release/` (with `.exe` on Windows). Keep the matching `assets/` directory
in the checkout. If you build outside the checkout, set `PLACES_ASSET_ROOT` to
the absolute path of that directory.

## Make a map

1. In `places-editor`, choose **New Map**, enter a name and pick a folder.
   The room starts with a floor, a ceiling and a light. Choose **Wall** and
   click two points along the far edge of the floor. Choose **Test Map** to
   walk up to the wall before saving. Press **Esc** to return to editing.
2. Choose **Build Map** for finished lighting. When it completes, click
   **Open Map Folder** to find the `.placesmap` beside the level source.
3. In `places`, choose **Explore → Import file**, select the `.placesmap`,
   then open the map in **Explore**.

To share all levels and their editable sources, use **Project/Export →
Export complete project**. See [saving and building](docs/EDITOR.md#saving-and-building)
for lighting options and [installation](docs/INSTALLATION.md) for import paths.

## Controls

These are the 0.14.0 defaults. Change gameplay bindings in **Settings → Controls**.

| Action | Default |
| --- | --- |
| Move | `W` `A` `S` `D` |
| Look | Mouse or arrow keys |
| Jump or swim up | `Space` |
| Crouch | Hold `C` |
| Interact or pick up a prop | `E` |
| Throw a carried prop | Left click with no tool drawn |
| Toggle flashlight | `F` |
| Draw or holster the crowbar on maps that grant it | `1` |
| Wave in multiplayer | `K` |
| Chat in multiplayer | `T` to type, `Enter` to send |
| Open the pause menu | `Esc` |

In a LAN session the world keeps running while the pause menu is open.

## Documentation

- [Installation, map imports and storage](docs/INSTALLATION.md)
- [Level editor](docs/EDITOR.md) · [Luau scripting](docs/EDITOR.md#luau-source-workflow) · [Map compiler](docs/MAP_COMPILER.md)
- [Architecture](docs/ARCHITECTURE.md) · [Engine](docs/ENGINE.md) · [Game](docs/GAME.md)
- [Documentation index and version history](docs/README.md)

## License

Places is available under the [MIT license](LICENSE).
See the [third-party notices](THIRD_PARTY_LICENSES.txt).
