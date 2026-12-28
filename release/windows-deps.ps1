# Official, hash-pinned SDL and the Visual C++ runtime from the VS install.
param([switch]$CheckOnly)

$ErrorActionPreference = 'Stop'
function Get-VerifiedArchive($url, $sha, $name) {
    $zip = Join-Path $env:RUNNER_TEMP "$name.zip"
    Invoke-WebRequest $url -OutFile $zip
    if ((Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant() -ne $sha) {
        throw "Checksum mismatch: $name"
    }
    Expand-Archive $zip -DestinationPath (Join-Path $env:RUNNER_TEMP $name)
}
Get-VerifiedArchive 'https://github.com/libsdl-org/SDL/releases/download/release-3.4.22/SDL3-devel-3.4.22-VC.zip' '8e2abf2c6a0d91593b1cc9af6da5368f916da7fc8defae1bb1921247ba30954b' 'places-sdl'
$sdl = Join-Path $env:RUNNER_TEMP 'places-sdl/SDL3-3.4.22'
if (!(Test-Path "$sdl/lib/x64/SDL3.lib" -PathType Leaf)) { throw 'SDL3 x64 import library is missing' }
$vswhere = "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe"
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if ($LASTEXITCODE -ne 0 -or !$vs) { throw 'Visual Studio C++ tools are missing' }
# sdl3-sys falls back to SDL3.lib when pkg-config is disabled.
"SDL3_NO_PKG_CONFIG=1" >> $env:GITHUB_ENV
"RUSTFLAGS=-Lnative=$sdl/lib/x64" >> $env:GITHUB_ENV
if ($CheckOnly) { return }

# Only packaging needs the redistributable binaries and their notices.
$root = Join-Path $env:RUNNER_TEMP 'places-runtime'
New-Item -ItemType Directory -Path "$root/licenses" -Force | Out-Null
Copy-Item "$sdl/lib/x64/SDL3.dll" $root
Copy-Item "$sdl/LICENSE.txt" "$root/SDL3-LICENSE.txt"
$crt = Get-ChildItem "$vs/VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT" -Directory |
    Sort-Object FullName -Descending | Select-Object -First 1
if (!$crt) { throw 'Visual C++ x64 redistributable is missing' }
foreach ($dll in @('msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')) {
    Copy-Item (Join-Path $crt.FullName $dll) $root
}
if (!(Test-Path "$vs/Licenses")) { throw 'Visual Studio license notices are missing' }
Copy-Item "$vs/Licenses" "$root/licenses/VisualStudio" -Recurse
@'
Visual C++ runtime DLLs are distributed from the licensed Visual Studio installation
on this GitHub-hosted runner. See the accompanying VisualStudio license notices.
Redistribution list: https://learn.microsoft.com/visualstudio/releases/2022/redistribution
SDL is distributed with SDL3-LICENSE.txt.
'@ | Set-Content "$root/licenses/RUNTIME-NOTICES.txt"
"PLACES_WINDOWS_RUNTIME=$root" >> $env:GITHUB_ENV
$root >> $env:GITHUB_PATH
