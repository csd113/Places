# Installation and paths

Ship the executable **and** its external `assets/` payload. Maps are optional:
a complete installation starts with zero maps and opens Explore with import
instructions. Missing required resources are a startup error, distinct from an
empty map list. The player never compiles a map at startup.

The Windows release `places.exe` uses the GUI subsystem, so opening it from
Explorer starts the game without a terminal. Explicit game CLI arguments or
`PLACES_VERBOSE=1` attach to an existing caller console when available; redirected
output remains usable. PowerShell scripts should wait explicitly for a GUI
executable, for example with `Start-Process -Wait`. Debug game builds and the
editor/compiler retain console entry points. Normal player errors still use the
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
The local packager still stages both Mac layouts for development and supports
`--bin-dir` for release binaries built into a separate Cargo target directory.

For [0.14.0](https://github.com/csd113/Places/releases/tag/v0.14.0), choose
**Explore → Import file** and select `Places-0.14.0-Demos.zip` or either
individual demo, Dead Shift or The Long View. The same files work with
`places --import <package>`. Leave the ZIP and `.placesmap` files intact.
The individual maps are complete
editable project packages: compiler `import-project <package> --out <new-folder>`
recovers their authoring sources. Shared textures, models and audio stay with
the app and are not duplicated in the levels download.

The separate collection inventory in `release/release-projects.json` contains
three packages, 16 member maps and 32 Static/Full variants. It includes the
nine-member Quiet Collection, all four Beam chapters and the three-member Long
Way Home. Backrooms and five other retired projects retain their complete
editable content in the [tracked archive](https://github.com/csd113/Places/blob/v0.14.0/maps/archive/projects/README.md).
The inventory excludes archived projects, development gyms, labs and fixtures.
Existing user imports and published 0.13.0 downloads remain available.
The application-owned menu is separate from this gameplay inventory.

Release builders stage the levels ZIP with the compiler that prepared its maps.
The same prebaked levels can then be imported on either supported platform;
players do not need to rebuild them. Developer `verify --require-current`
checks include compiler preparation identity, which can differ between Mac and
Windows even with matching source. For example, after preparing maps on Mac:

```sh
python3 release/package-levels.py /path/to/ReleaseMaps \
  /path/to/Places-0.13.1-Levels.zip --compiler /path/to/preparing/places-map-compiler
```

Each application package needs its own native game/editor/compiler and a menu
export prepared by that same release compiler. Open the unchanged saved
`maps/projects/menu` in Places Editor and choose **Project/Export > Export
complete project**. Use the resulting Static/Full `.placesmap` as the packager's
`--menu-package` input. Keep the checkout's bundled runtime menu unchanged.
Run the local preparation and packaging commands from the root of the matching
source checkout.

Make the matching SDL3 and Visual C++ runtime available while the Windows
compiler prepares the menu. The runtime directory supplied to the packager
must contain those DLLs and the Visual C++ notices.

```powershell
C:\Validated\places-editor.exe maps\projects\menu --asset-root "$PWD\assets"
# In the editor, export to C:\Exports\menu.placesmap.
python release/package-windows.py --with-editor --bin-dir C:\Validated `
  --runtime-dir C:\Exports\Runtime --sdl-license C:\Dev\SDL3\LICENSE.txt `
  --menu-package C:\Exports\menu.placesmap `
  C:\Exports\Windows
```

On macOS, after building the native release executables:

```sh
target/release/places-editor maps/projects/menu
# In the editor, export to the absolute path for target/menu.placesmap.
sh release/package.sh --with-editor --menu-package target/menu.placesmap /path/to/new-export-parent
```

The levels packager never bakes: it validates every archive record and dependency,
requires every member current against maintained source, checks intact Static/Full
lighting, and refuses extra/missing packages or an existing output. `LEVELS.json`
records source/compiler/catalog identities, membership, sizes and SHA-256 hashes.
The outer ZIP stores the already-compressed packages unchanged. Use the Windows
packager without `--maps` for this release layout; `--maps` remains an explicit
developer combined-install export option. Both commands above stage the app
without gameplay maps.
Native Mac build, launch, dependency/signing and same-levels-ZIP acceptance are
required on the Mac; Windows preparation or cross-compilation cannot establish
those results. A compiler preparation fingerprint can include its host target;
the levels receipt identifies the actual preparing compiler.

See the [0.13.1 acceptance report](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/reports/release-0.13.1.md)
for the native checks behind that release.

## Desktop verification from source

Before publishing any new Places release, record and verify a fresh native
gameplay video using that exact release candidate. Show the new features and
standout features shipping in the release. Routine development pushes follow
the standard development checks.

Run the source gate before preparing a release. It checks the maintained
editor projects, the shipped asset catalog and file references, the real
geometry and weather admission code, and the production Luau boundary.
It does not bake levels. Use Python for the source and release checks.

```sh
cargo fmt --all --check
cargo check --locked --workspace --all-targets --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace
cargo clippy --locked --release --workspace --all-targets --all-features -- -D warnings
cargo build --locked --release --workspace --all-features
python3 release/verify_desktop.py source
python3 -m unittest discover -s release/tests -v
git diff --check
```

The release suite covers hosted publishing gates, native Windows packaging,
macOS bundle/export safety, map archive integrity and package comparison.
On Windows, use `python` and a native compiler for the staging fixture.
The POSIX packaging and rollback fixture runs on a POSIX host with `sh`.
The native geometry regressions are in the Cargo run. For an explicit
read-only check of a selected source, run
`places --check-geometry --level <level.json>` with `PLACES_ASSET_ROOT` pointing
to the checkout's assets.

Use the packager commands above to verify the menu against the **final staged
assets**, with the matching editor export supplied via `--menu-package`. Verify
command discovery independently from a clean working directory with
`python3 release/verify_desktop.py install <export-parent>/Places`. On a Mac
run the same check on `<export-parent>/Places.app` and verify its signature with
`codesign --verify --deep --strict <export-parent>/Places.app`. Add
`--game-only` when verifying an installation staged without the editor and
compiler. The check confirms that the launcher found the installed asset root.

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

Check already prepared gameplay exports without producing a ZIP or rebaking:

```sh
python3 release/package-levels.py /path/to/ReleaseMaps --check-only \
  --compiler /path/to/preparing/places-map-compiler
```

This checks all inventory members, Static/Full lighting, packaged weather,
exact recoverable source bytes and current compiler/catalog identity. Export
gameplay maps only when needed for a native or release check. Template/source
validation and the desktop smoke checks do not require those exports.

## Installed resources

```text
Places/
  places                     places.exe on Windows
  places-map-compiler             optional authoring tool
  places-editor              optional basic authoring application
  lib/libSDL3.0.dylib         macOS runtime, included by the exporter
  SDL3-LICENSE.txt            license for the exact bundled SDL runtime
  MACOS_RUNTIME.json         runtime identity and ad-hoc signing receipt
  assets/
    catalog.json, gameplay.json
    shared/, environments/, entities/, diagnostic/, audio/
    levels/                  optional compiled .placesmap files
  docs/INSTALLATION.md
  THIRD_PARTY_LICENSES.txt
```

Mac bundles place executables under `Contents/MacOS/` and this resource payload
under `Contents/Resources/`. Unix prefix layouts may use `bin/places` alongside
`share/places/assets/`. These paths are discovered from the executable, never
from the process working directory. No writes are required in the installation.

`sh release/package.sh [--with-compiler | --with-editor] [--menu-package <file>] [--maps <directory>] <export-parent>`
stages the flat layout and Mac bundle from existing release binaries. It copies
licenses, sound credits and runtime resources, excludes source artwork/masters,
and includes no maps unless explicitly requested. Every export needs the matching
release compiler to validate the bundled menu against final staged assets and
current menu source. Use `--menu-package` when the checkout's menu does not match
the host compiler. The compiler is included in the payload only when requested.
`--maps` validates existing
packages against the staged assets; it does not bake maps. `--with-editor` includes
the compiler, player and editor instructions. On macOS the exporter copies the
linked SDL3 runtime and its license, rewrites player/tool load commands to relative
paths and ad-hoc signs the completed payload. Unexpected non-system dependencies
stop the export before publication. Apple system frameworks remain OS-provided.
The runtime license is found beside the installed SDL prefix; a nonstandard SDL
installation can supply `PLACES_SDL_LICENSE=/absolute/path/LICENSE.txt`.
This is a host-architecture export. Developer ID signing, notarization, native
installers and Linux native acceptance remain deferred. Windows portable-player
acceptance is documented below and does not establish clean-OS installer coverage.
Ad-hoc signing does not grant Gatekeeper trust to downloaded software.
The effective minimum macOS version is the highest deployment target declared
by the executables and bundled SDL3; it is recorded in `MACOS_RUNTIME.json` and
the bundle's `LSMinimumSystemVersion`. Targeting an older macOS from Rust alone
does not make the payload compatible if the linked SDL3 needs a newer system.

## 0.15.0 hosted downloads

The Windows portable ZIP includes the game, editor and CLI compiler; see
`Start Here.txt` after extraction. The Apple silicon ZIP contains one
`Places.app` with the editor and compiler under `Contents/MacOS`. For either
package, choose **Build/Edit Levels** in the game to open the editor. Use the
standalone map compiler executable with `--help` for command-line builds.
Download official demos as separate `.placesmap` files and import each from
**Explore → Import file**. GitHub displays SHA-256 digests alongside assets.

Before attaching a demo, run `python3 release/hosted.py check-map /path/to/demo.placesmap`
with a matching release compiler (use `--compiler` if it isn't under
`target/release`). This validates the package and requires a distinct thumbnail
for each level. Import that exact file in the game and visually check each
thumbnail in the level selector before attaching the map directly to the draft.
Do not attach a duplicate demos ZIP.

Both native GitHub runners package the same checked-in
`assets/shared/menu/scene.bin`. The runtime compiler validates the menu and
its referenced inputs for each platform, but CI never bakes or compiles the
menu. To refresh it, make a strict GPU build of the existing menu project on
either platform, verify it with that platform's release compiler, replace the
checked-in artifact and update `release/menu-provenance.json` together. The
receipt records the actual bake backend, the menu digest and the value of
`menu_inputs_digest()` in `release/hosted.py`.

Optional macOS notarization uses **only** the matching release tag and GitHub
Actions secrets: `PLACES_MACOS_P12` (base64 of the Developer ID certificate and
private key archive), `PLACES_MACOS_P12_PASSWORD`, `PLACES_MACOS_IDENTITY`,
`PLACES_NOTARY_APPLE_ID`, `PLACES_NOTARY_PASSWORD` (app-specific password), and
`PLACES_NOTARY_TEAM_ID`. Configure all six or none. No secrets means ad-hoc
signing only; partial or invalid credentials fail the macOS job.

## Windows portable game and authoring tools


For your first install, extract the ZIP's entire `Places` folder to a stable
location you choose, such as `C:\Games\Places`. Open `places.exe` in that folder.
Use `places-editor.exe` for the editor.
`Places/places-map-compiler.exe` is the command-line compiler. The x64 player,
editor viewport and compiler reflection
capture require a Vulkan-capable GPU and a working Windows Vulkan driver. If
Places cannot open a compatible device, install or update the graphics driver
from your GPU vendor. The ordinary renderer does not require NVIDIA hardware
or ray-query support. Rust, Python and the repository are not runtime
dependencies.

When upgrading, extract the new ZIP separately and close the player, editor and
map compiler. Replace the whole installed `Places` folder with the new ZIP's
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
checkout root. Use the same `C:\Validated` binaries and prepared menu as above,
plus a directory of verified gameplay packages. Add `--with-editor` to include
both authoring tools.

```powershell
python release/package-windows.py --with-editor --bin-dir C:\Validated `
  --runtime-dir C:\Exports\Runtime --sdl-license C:\Dev\SDL3\LICENSE.txt `
  --menu-package C:\Exports\menu.placesmap --maps C:\Exports\ReleaseMaps `
  C:\Exports\Candidate
```

The runtime directory supplies `SDL3.dll`, `msvcp140.dll`, `vcruntime140.dll`,
`vcruntime140_1.dll` and a `licenses/` folder with the required Visual C++
notices (or pass `--runtime-notices <directory>`). The Vulkan driver and
loader come from the system or the GPU driver installation, not the payload.
The exporter preserves those notices and the exact SDL license alongside the
payload. It validates PE
architecture and every selected package against the staged assets, then checks
the staged player's complete discovered member inventory. It never bakes maps.
Use a new output root: an existing `Places` product is refused. `WINDOWS_RUNTIME.json`
records actual input identities and source-worktree status; `PAYLOAD_SHA256.json`
covers the payload files. `--build-receipt` can preserve the exact gated build/source
receipt. The Unix shell exporter is not the Windows packaging entry point.

## macOS launch

Build and export from the checkout root, retaining the verified collection in
`assets/levels`. Prepare the menu with the same newly built release tools as
in the macOS menu-export example above:

```sh
cargo build --locked --release --workspace --all-features
# Export the menu from the editor to the absolute path for target/menu.placesmap.
sh release/package.sh --with-editor --menu-package target/menu.placesmap \
  --maps assets/levels "$HOME/Places Exports/0.13.0"
```

Keep the entire `Places` directory together when moving it. Launch the direct
binary from Terminal; neither `cd` into the installation nor a resource override
is needed. Quote paths containing spaces:

```sh
"$HOME/Places Exports/0.13.0/Places/places"
"$HOME/Places Exports/0.13.0/Places/places" --paths
"$HOME/Places Exports/0.13.0/Places/places" --import "$HOME/Downloads/example.placesmap"
"$HOME/Places Exports/0.13.0/Places/places-editor" "/absolute/path/my project"
```

The equivalent bundle binaries live at `Places.app/Contents/MacOS/`; its SDL3
runtime lives in `Contents/Frameworks/`. Native acceptance uses these direct
binaries. The two layouts contain the same resources and share the default user
profile. The exporter never changes the source binaries in `target/release`.

## Quiet Collection

The maintained environment distribution is `environments.placesmap`: Central
Hub plus eight destinations, with only the hub exposed in Explore. Each
destination has a physical return door. The former eight standalone environment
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
from the checkout root once the verified collection is in `assets/levels` and
the matching prepared menu is available. This validates and copies packages
without baking. Include the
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

A `.placesmap` carries prepared world records, semantics, lighting/captures and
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
The body stays hidden in normal first-person play, even when looking down.
On maps that enable health, death uses the existing physical ragdoll and keeps
the view attached to its head, including roll. Healing does not revive a dead
player; an explicit reset or respawn starts a new body. Tool arms and multiplayer
spectating are not yet implemented.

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
The 0.13.0 player uses a dedicated bundled live-menu scene, independent of
optional gameplay maps. A map-free install offers the live menu, empty Explore
with import guidance, Settings and Credits. The exporter always includes the
menu scene and its dependencies.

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

Use `paths::assets()`, `paths::user()` and `paths::initialize_user()`; do not add
another resolver. `UserPaths::projects()` is a default folder, not a project
manifest. Keep `ProjectFolder::open` and confined `ProjectPath` source resolution.
Save validated authoring documents atomically, then invoke `places-map-compiler build
<project> --level <id> --out <explicit-output.placesmap>`; installed compiler
discovery works without `--asset-root`. `BuildRequest.asset_root` should come from
the same resolver. The default output still uses `project::output_path`.

### Offline GPU lighting bakes

Fresh Full bakes require Vulkan RTX on Windows and native Metal ray queries on
macOS. Both run the same GPU transport stages with shared CPU scene preparation.
Reflection capture and GPU prefiltering use Metal on macOS and Vulkan on
Windows, on a renderer device separate from the lighting transport. If a
required stage or adapter fails, the compiler reports the cause and leaves
the existing package intact. On other platforms, select CPU explicitly to
build Full lighting. Static-only builds do not require a bake device.

In the editor, **Project > Bake status / reuse > Use GPU for lighting bakes**
starts checked. The editor saves this preference for Final Build, Build & Play,
complete Export and updates to opened packages. Uncheck it to use the CPU
solver and CPU reflection prefilter. Launching the editor with
`PLACES_BAKE_BACKEND=cpu` also forces CPU baking for that session. The bake
panel shows this override and the checkbox keeps its saved state. When the
checkbox is on, the compiler also honors explicit GPU backend selections from
the editor's launch environment.
The existing renderer still rasterizes reflection faces during probe capture.

For the compiler CLI, `PLACES_BAKE_BACKEND=auto` is the default.
`PLACES_BAKE_BACKEND=cpu` forces the CPU solver and prefilter, including with
the legacy `PLACES_BAKE_METAL=1` setting. Use
`PLACES_BAKE_BACKEND=rtx-full-required` on Windows or
`PLACES_BAKE_BACKEND=metal-full-required` on Mac to explicitly select the same
GPU policy as Auto. The compatibility name `rtx-full` now uses that same
required Vulkan policy. The explicit `rtx`, `rtx-unchecked` and Mac
`metal-certified` diagnostic modes intentionally mix CPU and GPU work and
are not Full GPU bake proofs. `PLACES_BAKE_FULL_TRIANGLES=2000000..4000000` is an
explicit Full-bake trial opt-in; the production default remains 2,000,000. The
trial still has to pass the adapter buffer/binding, acceleration-structure,
staging, phase-storage and bounded wait checks, and no default is promoted
without strict Metal and Vulkan validation.

For a fresh comparison, use the same editor-saved project and `--variants full
--force --json` with a new output and the same worker count for both backends.
`variant_stats[].lighting_backend` identifies the actual Full bake result, and
`variant_stats[].rtx_bake` records hardware attempts and fallback details,
including `full_direct[].fine_rect_rays` from GPU shadow queries.
A cache hit uses prepared lighting and runs no fresh bake. The required GPU
policy uses separate cache identities from older Auto/fallback and explicit CPU
builds. Complete-project results carry per-member Full stage receipts.

The [native editor guide](EDITOR.md), included with authoring installs, covers
source editing and save/build/play.
Its compiler/player paths can be overridden independently; editor play uses an
isolated profile below the shared user cache. Project-local Luau, complete project
export/recovery and per-map menu artwork are implemented.
Custom runtime asset importing remains deferred. Historical packages with old
schemas may need re-exporting from maintained sources. A stale compiler identity
fails strict currentness checks but does not by itself make a package unplayable.
