# Installation and paths

For the [published 0.14.0 prerelease](../README.md#install-and-play-0140),
use the matching application and demo downloads. The development instructions
below target **0.15.0-dev**. That branch ships two executables, Places and
Places Editor, with a shared `assets/` folder. The editor runs the map compiler
in the application or from a terminal with `places-editor compile`.

An installation can start with zero maps. Open **Explore → Import file**
to install a matching `.placesmap`. Missing required assets stop startup.
The 0.15.0 player reads format 3 packages and renders lighting in real time.
Use the [editor](EDITOR.md#saving-and-building) to re-export older maps from
their editable projects. The player never compiles a map at startup.

The Windows release `places.exe` uses the GUI subsystem, so opening it from
Explorer starts the game without a terminal. Explicit game CLI arguments or
`PLACES_VERBOSE=1` attach to an existing caller console when available; redirected
output remains usable. PowerShell scripts should wait explicitly for a GUI
executable, for example with `Start-Process -Wait`. Debug game builds and
Places Editor retain console entry points. Normal player errors still use the
bounded diagnostics journal and native error notices described below.

## Distribution layouts

### 0.13.1 downloads

The downloads are `Places-0.13.1-macOS-arm64.zip`,
`Places-0.13.1-Windows.zip` (each with game, editor and compiler),
`Places-0.13.1-Levels.zip`, and the self-contained
[illustrated beginner’s PDF](https://github.com/csd113/Places/releases/download/v0.13.1/Beginners_Guide_to_Your_First_Places_Space.pdf).
The Mac archive contains both the application bundle and portable folder, with a bundled live
menu and shared runtime resources. It requires macOS 27.2 or newer and uses
ad-hoc signatures; it is not notarized. Gameplay `.placesmap` files belong only
in the levels ZIP; both app layouts contain an empty `assets/levels/` directory.
A fresh app opens the live menu, Settings, Credits and Explore's empty-library
import guidance. The Windows x64 package was built and checked natively on the
Razer running Windows 10 Home, build 19045; see the acceptance report for the
exact scope. Linux remains future scope.

### 0.14.0 hosted downloads

For 0.14.0 hosted builds, `Places-0.14.0-macOS-arm64.zip` contains only
`Places.app`. Choose `Places-0.14.0-macOS-arm64-Portable.zip` instead if you
want the executable folder. Neither download needs the other. Both include the
editor, compiler, runtime, and menu. Windows keeps the same portable layout.
Use the hosted build manifest and its checksums for the archive you downloaded.
For this historical release, the hosted builds used platform-specific menu exports.
Keep the assets and executables from the same download together. Older
applications do not read the new packed asset storage.

For [0.14.0](https://github.com/csd113/Places/releases/tag/v0.14.0), choose
**Explore → Import file** and select `Places-0.14.0-Demos.zip` or either
individual demo, Dead Shift or The Long View. The same files work with
`places --import <package>`. Leave the ZIP and `.placesmap` files intact.
The individual maps include their editable sources. Use the matching 0.14.0
tools to recover those projects. Shared textures, models and audio stay with
the app. See the [0.13.1 acceptance report](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.13.1.md)
for the checks behind the earlier release.

### 0.15.0 development packages

Run local packaging commands from the matching source checkout after building
the [production executables](#desktop-verification-from-source). The Windows
runtime directory must contain SDL3, the Visual C++ runtime DLLs and the
required notices. Both examples stage the applications without gameplay maps.
Neither requires a menu export.

```powershell
python release/package-windows.py --with-editor --bin-dir C:\Validated `
  --runtime-dir C:\Exports\Runtime --sdl-license C:\Dev\SDL3\LICENSE.txt `
  C:\Exports\Windows
```

On macOS, after building the native release executables:

```sh
sh release/package.sh --with-editor /path/to/new-export-parent
```

The Mac packager stages a flat folder for local checks alongside
`Places.app`. Only the app bundle goes in the hosted Mac ZIP. Use
`--bin-dir` to stage existing binaries from a different build directory.
For an optional combined developer installation, `--maps` selects existing
packages to validate and copy. The [hosted application ZIPs](#0150-hosted-packaging)
leave maps out.

## Desktop verification from source

Before publishing any new Places release, record and verify a fresh native
gameplay video using that exact release candidate. Show the new features and
standout features shipping in the release.

On branch pushes and pull requests, [Rust verification](../.github/workflows/rust.yml)
checks formatting and rejects tracked `.placesmap` files once on macOS. Both
macOS ARM64 and Windows x64 MSVC check and lint the shared library, game and
editor with the [pinned toolchain](../rust-toolchain.toml). These checks run
without authored maps or test fixtures. Production builds leave
`visual-diagnostics` and `parallel-physics` disabled.

```sh
cargo fmt --all --check
cargo check --locked --no-default-features --lib --bin places --bin places-editor
cargo clippy --locked --no-default-features --lib --bin places --bin places-editor -- -D warnings
git diff --check
```

For manual release preparation, build both optimized executables once.
The source check calls `places-editor compile` to check bounded Luau failures
and validate maintained editor projects and assets without a full level build.
Pass `--editor /absolute/path/to/places-editor` after `source` if the executable
is outside `target/release`.

```sh
cargo build --locked --release --no-default-features --bin places --bin places-editor
python3 release/verify_desktop.py source
python3 -m unittest discover -s release/tests -v
```

The release suite covers hosted publishing gates, native Windows packaging,
macOS bundle/export safety, map archive integrity and package comparison.
On Windows, use `python` and a native compiler for the staging fixture.
The POSIX packaging and rollback fixture runs on a POSIX host with `sh`.
For a read-only geometry check of a selected source, run
`places --check-geometry --level <level.json>` with `PLACES_ASSET_ROOT` pointing
to the checkout's assets.

Verify command discovery independently from a clean working directory with
`python3 release/verify_desktop.py install <export-parent>/Places`. On a Mac
run the same check on `<export-parent>/Places.app` and verify its signature with
`codesign --verify --deep --strict <export-parent>/Places.app`. Add
`--game-only` only for a developer installation staged without the editor.
The normal check verifies both launchers, checks for debug and path-remapping
sidecars and embedded build paths, and confirms that the player found the
installed assets. It runs both `places-editor --help` and
`places-editor compile --help` with isolated user storage.

The opt-in native installation acceptance is separate from that CLI smoke.
With a staged flat payload and a small, existing editor project and matching
package, run the acceptance harness on a native desktop:

```sh
python3 release/verify_installation.py \
  --installation <export-parent>/Places --project <tiny-project> \
  --package <tiny-project.placesmap> --out <fresh-evidence-directory>
```

It copies the payload and writes first-run, import and restart evidence only
to the isolated output. It is not part of automatic release packaging and
does not require any of the shipped gameplay projects.

### Check the maintained collection inventory

The [collection inventory](../release/release-projects.json) names the
nine-member Quiet Collection, four Beam chapters and three Long Way Home
levels. The [distribution list](../maps/levels/lineup.txt) covers only
the Quiet Collection. Neither list selects the public demos for a new release.
For the full inventory, put the three complete project exports together in a
directory and check them without producing a ZIP.

```sh
python3 release/package-levels.py /path/to/ReleaseMaps --check-only \
  --editor /path/to/preparing/places-editor
```

Use the editor that prepared the exports. Strict `verify-project --require-current`
checks include compiler inputs that can differ between build targets. The same
playable packages can be used with matching assets on either supported desktop.
The check rejects missing or extra packages and validates each member’s
format 3 world, capabilities, dependencies, weather, ground materials and
exact recoverable source bytes. Source checks and application packaging do
not need these exports.

## Installed resources

```text
Places/
  places                     places.exe on Windows
  places-editor              places-editor.exe on Windows, includes compile
  lib/libSDL3.0.dylib         macOS runtime, included by the exporter
  SDL3-LICENSE.txt            license for the exact bundled SDL runtime
  MACOS_RUNTIME.json         runtime identity and ad-hoc signing receipt
  assets/
    catalog.json, gameplay.json
    shared/, environments/, entities/, diagnostic/, audio/, editor/
    levels/                  optional compiled .placesmap files
  docs/INSTALLATION.md, docs/EDITOR.md
  THIRD_PARTY_LICENSES.txt
```

Mac bundles place executables under `Contents/MacOS/` and this resource payload
under `Contents/Resources/`. Unix prefix layouts may use `bin/places` alongside
`share/places/assets/`. These paths are discovered from the executable, never
from the process working directory. No writes are required in the installation.

`sh release/package.sh [--with-editor] [--maps <directory>] <export-parent>`
stages the flat layout and Mac bundle from existing release binaries. It copies
licenses, sound credits and runtime resources, excludes source artwork/masters,
and includes no maps unless explicitly requested. `--with-editor` adds the
editor, its catalog previews, its guide and the integrated compiler. `--maps`
requires the matching editor in the build directory for validation even for
a game-only export. On macOS the exporter copies the
linked SDL3 runtime and its license, rewrites player/tool load commands to relative
paths and ad-hoc signs the completed payload. Unexpected non-system dependencies
stop the export before publication. Apple system frameworks remain OS-provided.
The runtime license is found beside the installed SDL prefix; a nonstandard SDL
installation can supply `PLACES_SDL_LICENSE=/absolute/path/LICENSE.txt`.
This is a host-architecture export. Developer ID signing and notarization
are limited to the hosted release workflow. Windows portable-player
acceptance is documented below and does not establish clean-OS installer coverage.
Ad-hoc signing does not grant Gatekeeper trust to downloaded software.
The effective minimum macOS version is the highest deployment target declared
by the executables and bundled SDL3; it is recorded in `MACOS_RUNTIME.json` and
the bundle's `LSMinimumSystemVersion`. Targeting an older macOS from Rust alone
does not make the payload compatible if the linked SDL3 needs a newer system.

## 0.15.0 hosted packaging

These are the target archive names for the development version. Use the
[published release](../README.md#install-and-play-0140) for available downloads.

| Download | Open the game | Open the editor | Compiler help |
| --- | --- | --- | --- |
| `Places-0.15.0-macOS-arm64.zip` | `Places.app` | **Build/Edit Levels** | `./Places.app/Contents/MacOS/places-editor compile --help` |
| `Places-0.15.0-Windows-x64.zip` | `Places/places.exe` | **Build/Edit Levels** or `places-editor.exe` | `.\places-editor.exe compile --help` inside `Places` |

Extract the whole ZIP. Keep the Windows DLLs and assets together as described
in `Start Here.txt`. The direct Mac editor is
`Places.app/Contents/MacOS/places-editor`. Both games open the main menu
without loading a level. Download demos individually and import each intact
`.placesmap` through **Explore → Import file**.

For each new or updated official map, capture a recognizable room, landmark
or encounter in-game on each shipping level. Check that the shot reads at card
size. Attach each image in the editor and export the complete project.
Use a static 16:9 RGB or RGBA PNG with eight bits per channel, at most
1280×720 and 4 MiB. The entry level can use the project thumbnail.
Run `python3 release/hosted.py check-map /path/to/demo.placesmap`
with a matching release editor (use `--editor` if it isn't under
`target/release`). This validates the package and requires a distinct thumbnail
for each level. Import that exact file in the game and visually check each
thumbnail in the level selector against its in-game shot. A placeholder or a
different map's image fails review. Attach only the reviewed file to the draft.
Keep already published maps unchanged.

The [hosted workflow](../.github/workflows/release.yml) runs only on numeric
`vMAJOR.MINOR.PATCH` tags or manual dispatch. It builds the exact event
revision once per native platform. On Apple silicon, `sh release/package.sh --build-app`
includes the Cargo build. Windows stages both optimized binaries with
the matching SDL3 and Visual C++ runtime files. Each runner extracts
its final ZIP to a path with spaces and checks installed asset discovery and
the native executables. A read-only job downloads both artifacts and checks
their revision, run, size and SHA-256. Upload is off by default. Only a manual
dispatch on the matching tag with `upload_to_draft` enabled can add the
verified ZIPs to an existing mutable draft. Keep receipts
and checksums in Actions. GitHub displays the digest of each release asset.

The verification job previews release notes using the archive names and
signing results. Put the two app links first in the release notes and README, followed by
direct links to the individual demos and the import instructions. Verify those
links against the release filenames. Omit demo bundles and duplicate app ZIPs.
Smoke-test the extracted game, icons, handoff and failure recovery on both
desktops. Build the same saved project through the editor and the headless
command. Compare their identities and records, import the exports and check
real-time lighting in the native player.

Optional macOS notarization uses **only** the matching release tag and GitHub
Actions secrets: `PLACES_MACOS_P12` (base64 of the Developer ID certificate and
private key archive), `PLACES_MACOS_P12_PASSWORD`, `PLACES_MACOS_IDENTITY`,
`PLACES_NOTARY_APPLE_ID`, `PLACES_NOTARY_PASSWORD` (app-specific password), and
`PLACES_NOTARY_TEAM_ID`. Configure all six or none. No secrets means ad-hoc
signing only; partial or invalid credentials fail the macOS job.

## Windows portable game and authoring tools


For your first install, extract the ZIP's entire `Places` folder to a stable
location you choose, such as `C:\Games\Places`. Open `places.exe` in that folder.
Use `places-editor.exe` for the editor. In PowerShell in that folder, run
`.\places-editor.exe compile --help` for the headless compiler. The x64 player
and editor viewport require a Vulkan-capable GPU and a working Windows Vulkan
driver. If
Places cannot open a compatible device, install or update the graphics driver
from your GPU vendor. The ordinary renderer does not require NVIDIA hardware
or ray-query support. Rust, Python and the repository are not runtime
dependencies.

When upgrading, extract the new ZIP separately, let any build finish and close
both applications. Replace the whole installed `Places` folder with the new ZIP's
inner `Places` folder at the same exact path. The version is in the outer ZIP
filename. Launch from the same path each time, such as `C:\Games\Places\places.exe`,
because Windows Firewall program rules use the executable's full path.
[Microsoft's firewall rule reference](https://learn.microsoft.com/en-us/powershell/module/netsecurity/set-netfirewallrule#-program)

Keep settings, imported maps, saves and editor projects outside the payload in
`%LOCALAPPDATA%\Places` or your configured writable roots so they survive the
replacement.

For development and validation, give each channel its own stable launch path,
such as `C:\Games\Places-dev\Places\places.exe` and
`C:\Games\Places-validation\Places\places.exe`. Set each channel's
`PLACES_STATE_ROOT`, `PLACES_CONFIG_ROOT` and `PLACES_CACHE_ROOT` to its own
writable locations outside the payload. If you set `PLACES_ASSET_ROOT`, point
it at that channel's matching assets. Record the build version and commit in a
build receipt or sidecar file.

For an optional combined developer install, run the native exporter from the
checkout root. Use the same `C:\Validated` binaries as above,
plus a directory of verified gameplay packages. Add `--with-editor` to include
Places Editor and its compiler.

```powershell
python release/package-windows.py --with-editor --bin-dir C:\Validated `
  --runtime-dir C:\Exports\Runtime --sdl-license C:\Dev\SDL3\LICENSE.txt `
  --maps C:\Exports\ReleaseMaps `
  C:\Exports\Candidate
```

The runtime directory supplies `SDL3.dll`, `msvcp140.dll`, `vcruntime140.dll`,
`vcruntime140_1.dll` and a `licenses/` folder with the required Visual C++
notices (or pass `--runtime-notices <directory>`). The Vulkan driver and
loader come from the system or the GPU driver installation, not the payload.
The exporter preserves those notices and the exact SDL license alongside the
payload. It validates PE
architecture and every selected package against the staged assets, then checks
the staged player's complete discovered member inventory.
Choose a new output root. The exporter refuses an existing `Places` product.
`WINDOWS_RUNTIME.json` records actual input identities. `PAYLOAD_SHA256.json`
covers the payload files. `--build-receipt` can preserve the exact gated build/source
receipt. The Unix shell exporter is not the Windows packaging entry point.

## macOS launch

From a development checkout on Apple silicon, install the
[Mac prerequisites](../README.md#build-placesapp-yourself-mac) and run
`sh release/package.sh --build-app`. Open `target/local-app/Places.app`.
This local app is ad-hoc signed without notarization.

For a combined developer installation, put only the selected verified packages
in `assets/levels` and stage the existing production binaries in a dedicated
output folder.

```sh
sh release/package.sh --with-editor \
  --maps assets/levels "$HOME/Places Exports/Development"
```

Keep the entire `Places` directory together when moving it. Launch the direct
binary from Terminal; neither `cd` into the installation nor a resource override
is needed. Quote paths containing spaces:

```sh
bin="$HOME/Places Exports/Development/Places"
"$bin/places" --paths
"$bin/places" --import "$HOME/Downloads/example.placesmap"
"$bin/places"
"$bin/places-editor" "/absolute/path/my project"
"$bin/places-editor" compile check-project "/absolute/path/my project"
```

The equivalent bundle binaries live at `Places.app/Contents/MacOS/`; its SDL3
runtime lives in `Contents/Frameworks/`. Native acceptance uses these direct
binaries. The two layouts contain the same resources and share the default user
profile. The exporter never changes the source binaries in `target/release`.

## Quiet Collection

The maintained environment distribution is `environments.placesmap`: Central
Hub plus eight destinations, with only the hub exposed in Explore. Each
destination has a return elevator. The former eight standalone environment
packages are retired; [the retirement inventory](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.12.0.md#environment-collection-0120-retirement)
records their exact IDs. It Only Exists in the Beam and The Long Way Home remain
separate active optional project packages. The Backrooms and the other retired
projects are preserved in the [project archive](https://github.com/csd113/Places/blob/v0.14.0/maps/archive/projects/README.md).

Import an existing collection package using the matching player and resources:

```sh
PLACES_ASSET_ROOT="$PWD/assets" ./target/release/places --import /absolute/path/environments.placesmap
PLACES_ASSET_ROOT="$PWD/assets" PLACES_LEVEL=hub ./target/release/places
```

For an installation export, use the [macOS combined-install command](#macos-launch)
from the checkout root once the verified collection is in `assets/levels`. This
validates and copies the packages. Include the
`environments/janitor_closet/` resources used by Pool; the exporter now carries them alongside
the other catalog resources. Keep user-imported maps and recovery copies intact;
the repository retirement does not delete anyone's installed user maps.

The asset catalog selects the installed `.glb` models. Each model carries its
own material images, including WebP images selected by `EXT_texture_webp`.
The game also reads standalone WebP textures and supports legacy PNG images
both inside models and in the catalog. Keep the entire installed asset folder
together. Some images and models share packed data that the game reconstructs
and checks against the original file hashes. `gameplay.json` is the
optional shared physical-profile sidecar (included by the exporter). Audio has its own
external catalog, WAV files and credits. WGSL shaders, completed-model review
metadata and a few font, diagnostic and fallback images are compiled into the executable.
Those small fallbacks do not replace the required installed library.

A `.placesmap` carries prepared world records, semantics and
dependency identities. Shared model/image/sound resources still come from the
installation. Its dependency checks reject missing or changed files before play.
Custom texture/model/sound importing is reserved, not implemented.

## Writable storage and first launch

| Platform | Data | Settings | Cache |
| --- | --- | --- | --- |
| macOS | `~/Library/Application Support/Places` | data directory | `~/Library/Caches/Places` |
| Windows | `%LOCALAPPDATA%\Places` | data directory | data directory's `cache/` |
| Linux/Unix | `${XDG_DATA_HOME:-~/.local/share}/places` | `${XDG_CONFIG_HOME:-~/.config}/places` | `${XDG_CACHE_HOME:-~/.cache}/places` |

Data owns `levels/` (installed maps), `import/` (drop-in inbox), `projects/`
(default authoring workspace), `saves/` (collection completion receipts) and
`diagnostics/`. Settings are `settings.json`
under the settings directory. Projects may live elsewhere: a project root is an
explicit authoring folder, never an inference from the resource or data root.

The **Player > Body colour** setting in **Settings > Multiplayer** selects the
local mannequin's colour and saves it with the other preferences. The default is
muted teal (`#4F7774`); existing settings acquire that default without changing
other preferences.
First-person play shows the hands during supported interactions.
On maps that enable health, death uses the existing physical ragdoll and keeps
the view attached to its head, including roll. Healing does not revive a dead
player. An explicit reset or respawn starts a new body.

The player persists settings, installed packages and saved editor projects.
Quiet Collection favor completions also persist as small atomic JSON receipts
under `saves/`, keyed to the canonical installed package path and declared project
identity. Standalone level identities use a separate namespace. A different
project installed at the same filename cannot inherit or clear its predecessor's
progress; rebuilding the same project at that filename preserves it.

The exact prior canonical/raw path-only receipt can migrate on first use while
its original bytes remain intact. One bounded, exclusively created migration-owner
record at that canonical installation assigns the old receipt to the first
project that adopts it. It cannot be adopted again by a different project.
Different filenames or bundled/imported copies are never merged. A corrupt or
inaccessible scoped receipt cannot fall back to pre-reset legacy data. Its original
bytes are preserved: ordinary completions stay in the session and cannot overwrite
unreadable data. Repair the receipt and restart to load it, or confirm the separate
CLEAR operation to replace it with an empty valid save. A failed clear preserves
the old file and live progress. Player position and moved physics objects reset
on a new visit; this is not a general world-state save/load system.
First-run and relaunch preserve existing saves. A separate confirmed collection
reset publishes an empty receipt before clearing live favors, invalidates older
gameplay checkpoints and retains other installations' saves. Save/reset failures
remain visible; an unsuccessful clear retains remembered progress.
The 0.15.0 menu opens independently of installed gameplay maps. An empty
**Explore** shows import guidance. **Build/Edit Levels** opens the bundled
editor. Find **Credits** at the bottom of **Settings**.

On first player launch, required directories are created and checked for write
access. Existing files are preserved. A non-directory, inaccessible or unwritable
location fails with its path and recovery override. Writable roots and their
derived directory symlinks cannot point inside the immutable asset tree. Local
storage is trusted; these checks are not a sandbox against concurrent filesystem
mutation by another process. There is no automatic move/delete of legacy state
beside a previous executable; copy wanted maps/settings deliberately.

## Overrides and precedence

`engine::paths` is the single path policy for game, compiler and editor.

* Assets: explicit compiler `--asset-root` / `PathConfig::resolve_assets(Some(..))`
  > `PLACES_ASSET_ROOT` > executable-relative layout > actual Cargo checkout.
  The canonical argument is the directory containing `catalog.json`; the legacy
  package root containing `assets/catalog.json` is also accepted by both tools.
  An explicit invalid override or an existing broken installation errors instead
  of silently selecting another tree. The launch directory is never searched.
* A binary actually below the build checkout's `target/` can use that checkout's
  assets, including release developer builds. A copied binary cannot use its
  compile-time checkout path. Pin `PLACES_ASSET_ROOT` for other developer layouts.
* `PLACES_STATE_ROOT` overrides data and, by default, settings and `cache/` below
  that root. This preserves the existing isolated/portable-state convention.
* `PLACES_CONFIG_ROOT` and `PLACES_CACHE_ROOT` override their respective locations
  even when `PLACES_STATE_ROOT` is present. With no overrides use the table above.
  There is no implicit writable-portable mode beside the executable.

Relative explicit overrides resolve against the launch directory once; absolute
paths are recommended for launches from several directories. Spaces and Unicode
are preserved. Empty Places overrides fail; missing platform homes fail instead
of falling back to the launch or install directory. XDG values must be absolute;
empty XDG values use the platform default. Process resource/storage selections
are cached independently. Call `paths::configure_assets` before resource use;
changing an already selected tree is rejected. No environment mutation is needed.

## Import and diagnose

Run `places --paths` to print the resolved directories as JSON and initialize
user folders. `places --list-levels` prints installed playable IDs and full paths.
Both commands validate required resources and report configuration errors.

In Explore choose **Import file** and select a compiled `.placesmap` or a ZIP
containing compiled maps. A ZIP reports the result for each map and can add maps,
but it cannot replace an installed map. To use the inbox instead, choose **Open
folder**, copy `.placesmap` files there, then choose **Scan folder**. The inbox
source remains available. Imports are staged, bounded,
validated and atomically published to user `levels/`; failed validation leaves
existing maps intact. The legacy `levels/import/` inbox and direct discovery in
user `levels/` still work. Raw authoring files are not playable. Open their
containing project folder in Places Editor and export a compiled map first.

`places --import /absolute/path/map.placesmap` uses the same import path without
opening a window. It prints the level ID, the installed path, and the outcome
(`installed-or-updated` or `unchanged`) as tab-separated fields. Then launch
normally or select an installed ID with the
existing `PLACES_LEVEL` developer override. For a ZIP, use `places --import /absolute/path/maps.zip`
to get an archive report instead. Imported maps persist across restart
and changes of working directory. Same-file/repeated imports are safe. To update
an installed map, import the new `.placesmap` on its own, using the same ID and
filename. A different ID at the same filename, a duplicate ID at another filename,
nonportable filenames and ASCII case collisions are rejected. Bundled map IDs retain discovery precedence;
an import cannot silently hide behind a bundled map. Unicode filename equivalence
follows the native filesystem; Windows/Linux native path acceptance is still due.

## Editor and compiler integration

The editor uses `UserPaths::projects()` as the default workspace and
`ProjectFolder::open` to resolve a project’s declared files. **Build Map**
saves and prepares the selected level. **Project/Export → Export complete
project** includes every level and the editable source files. Both run the
shared compiler on a worker inside Places Editor.

From a terminal, pass `compile` as the first argument to the same executable.
For a project named `compile`, use `places-editor ./compile` to edit it.
The following commands use an editor-saved project and a new output path.

```sh
places-editor compile check-project "/absolute/path/my project"
places-editor compile build "/absolute/path/my project" --level entry --out "/absolute/path/room.placesmap"
places-editor compile verify "/absolute/path/my project" --level entry --package "/absolute/path/room.placesmap" --require-current
```

Replace `entry` with the declared level ID. Without `--level`, the editor
builds the project’s entry level. Without `--out`, a level build uses a
`.placesmap` beside its source. See the
[command-line contract](MAP_COMPILER.md#command-line-contract) for project
export, recovery, worker limits, machine-readable progress and cancellation.

### Graphics and map preparation

The [map compiler](MAP_COMPILER.md#what-a-build-does) needs the matching
assets and no GPU. The game and editor use wgpu with Metal on macOS and
Vulkan on Windows and Linux. [Runtime lighting](ENGINE.md#real-time-lighting)
uses compute shaders and raster depth. The same map works on every lighting
tier admitted by the device. Use `PLACES_VERBOSE=1` to check adapter selection.

The [native editor guide](EDITOR.md), included with authoring installs, covers
source editing and save/build/play.
**Test Map** previews unsaved work. **Project/Export → Play export** opens
the most recent build in the player using an isolated profile below the user
cache. The player defaults to the sibling executable. Override its path with
`--game` or `PLACES_GAME` when working with separate builds.
Custom runtime asset importing remains deferred. Historical packages with old
schemas may need re-exporting from maintained sources. A stale compiler identity
fails strict currentness checks but does not by itself make a package unplayable.
