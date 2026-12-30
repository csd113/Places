<p align="center">
  <img src="https://raw.githubusercontent.com/csd113/Places/main/assets/shared/branding/places.png" alt="Places" width="180">
</p>

<h1 align="center">Places</h1>
<p align="center"><strong>Take a walk. Stay a while.</strong></p>

Places is an open-source sandbox game engine written in Rust. Build a space in
the native level editor, walk through it in first person, and invite a friend
over your local network. Rapier handles physical objects, AI navigation guides
characters through the world, and sandboxed Luau scripts let you decide what
happens when someone opens a door or flips a switch.

**Download Places 0.14.0** · [Mac (Apple silicon)](https://github.com/csd113/Places/releases/download/v0.14.0/Places-0.14.0-macOS-arm64.zip) · [Windows x64](https://github.com/csd113/Places/releases/download/v0.14.0/Places-0.14.0-Windows.zip)

Each 0.14.0 ZIP includes the game, level editor and command-line compiler.
Choose a [published demo](#install-and-play-0140) or
[build the 0.15.0 development version](#build-0150-from-source).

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

See the [0.14.0 overview](docs/0.14.0/README.md) and [full changelog](CHANGELOG.md).

## Install and play 0.14.0

1. Extract the application ZIP for your platform. Open **Places.app** on Mac
   or **places.exe** on Windows. Keep the extracted files together. The
   [0.14.0 prerelease](https://github.com/csd113/Places/releases/tag/v0.14.0)
   is ad-hoc signed on Mac without notarization and unsigned on Windows.
2. Download [Dead Shift](https://github.com/csd113/Places/releases/download/v0.14.0/Dead-Shift.placesmap)
   for up to four players or [The Long View](https://github.com/csd113/Places/releases/download/v0.14.0/The-Long-View.placesmap)
   for two.
3. Choose **Explore → Import file** and select the intact `.placesmap`.
   Repeat for the second demo.

The [illustrated beginner’s guide for 0.13.1](https://github.com/csd113/Places/releases/download/v0.13.1/Beginners_Guide_to_Your_First_Places_Space.pdf)
walks you through building and playing your first three-room space.

## Build 0.15.0 from source

Pre-release maps require a matching game version. Use the 0.14.0 downloads
above for the two published demos. To try 0.15.0, create a map in the
bundled editor or import a map exported for 0.15.0.

Desktop builds target macOS arm64 (Metal) and Windows x64 (Vulkan).
Ordinary play on Windows does not require ray queries. The repository pins
[Rust 1.101.0](rust-toolchain.toml). Install Git, rustup and the native
dependencies for your platform.

- **macOS** — Install the Xcode Command Line Tools and run
  `brew install sdl3 pkg-config`.
- **Windows** — Use the MSVC Rust toolchain and Visual Studio C++ build tools.
  Extract the SDL 3.4.22 Visual C++ development archive. Add its `lib/x64`
  folder to `LIB` for linking and `PATH` for running the executables. See the
  [Windows dependency setup](release/windows-deps.ps1) used in CI.

```sh
git clone --branch 0.15.0-dev https://github.com/csd113/Places.git
cd Places
cargo build --locked --release --no-default-features --bin places --bin places-editor
```

Cargo puts `places` and `places-editor` in `target/release/` by default
(with `.exe` on Windows). Keep the matching `assets/` directory in the checkout.
For a build outside the checkout, set `PLACES_ASSET_ROOT` to its absolute path.
The editor includes the [map compiler](docs/MAP_COMPILER.md). Run
`./target/release/places-editor compile --help` on Mac or
`.\target\release\places-editor.exe compile --help` in PowerShell for its
headless commands.

Production builds leave the development `visual-diagnostics` and experimental
`parallel-physics` features off. The [native checks](docs/INSTALLATION.md#desktop-verification-from-source)
use the same feature selection.

### Make a map and play together

Start with the [Places Wiki](https://github.com/csd113/Places/wiki) for a guided
first room, or follow these steps with the 0.15.0 development build.
To work with an AI agent, ask it to read the
[native map-building guide](https://github.com/csd113/Places/blob/0.15.0-dev/docs/ai-levelbuild-doc.md)
and describe the place you want it to build.

1. Choose **Build/Edit Levels** on the 0.15.0 main menu or open `places-editor`.
   Choose **New Map**, enter a name and pick a folder.
   Check the room and its light in **Authored lighting**. Choose **Test Map**
   to walk around before saving. Press **Esc** to return to editing.
2. Choose **Save Map** to keep your editable project. **Build Map** prepares
   the selected level for play. When it finishes, open **Project/Export**
   and choose **Show folder** to find the `.placesmap`. **Play export**
   tries that file in a separate player profile.
3. In `places`, choose **Explore → Import file**, select the `.placesmap`,
   then open the map in **Explore**.
4. To host, press **Esc** and choose **Open Map to Local Multiplayer**.
   Guests on the same build choose **Explore → Search for Local Games**.

For linked levels, choose **Project/Export → Export complete project**.
The resulting `.placesmap` includes every level and its editable sources.
Lighting runs in real time in both the editor and the game. See
[saving and building](docs/EDITOR.md#saving-and-building) for export options
and [installation](docs/INSTALLATION.md) for import paths.

## Controls

Change the default gameplay bindings in **Settings → Controls**.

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

- [Editor guide](docs/EDITOR.md) · Basic and Advanced tools, lighting, play and export.
- [Installation, map imports and storage](docs/INSTALLATION.md)
- [Level editor](docs/EDITOR.md) · [Luau scripting](docs/EDITOR.md#luau-source-workflow) · [Map compiler](docs/MAP_COMPILER.md)
- [Architecture](docs/ARCHITECTURE.md) · [Engine](docs/ENGINE.md) · [Game](docs/GAME.md)
- [Documentation index and version history](docs/README.md)

## License

Places is available under the [MIT license](LICENSE).
See the [third-party notices](THIRD_PARTY_LICENSES.txt).

## Build Places.app yourself (Mac)

This command targets public `main` once it includes the 0.15.0 packager.
Until then, use the [development build](#build-0150-from-source) above.
On an Apple silicon Mac, install Git, rustup, Xcode Command Line Tools,
Python 3.11+ and Homebrew's `sdl3` and `pkg-config`. Run it in a writable
directory. It stops if `Places` already exists.

```sh
mkdir Places && git clone --depth 1 --branch main https://github.com/csd113/Places.git Places && (cd Places && sh release/package.sh --build-app)
```

Open `Places/target/local-app/Places.app` to play or choose **Build/Edit Levels**.
The bundled editor also accepts `compile` from Terminal. This local build is
ad-hoc signed without Apple notarization. GitHub Actions builds the official
downloads.
