#!/usr/bin/env python3
"""GitHub-hosted application packaging and additive uploads to an existing draft.

Never create tags/releases, publish a draft, replace assets, or build gameplay maps.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import plistlib
import re
import stat
import struct
import subprocess
import sys
import tempfile
import tomllib
import urllib.parse
import zipfile

from package_zip import PackageZip, archive_path_identity
from verify_desktop import smoke_payload

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / 'target/hosted-release'
PLATFORMS = ('macOS-arm64', 'Windows')
PRODUCTS = {
    'macOS-arm64': ('macOS-arm64', 'Places.app', 'Contents/MacOS/places', 'app'),
    'Windows-x64': ('Windows', 'Places', 'places.exe', 'portable'),
}


def run(*args: str | Path, **kwargs) -> str:
    try:
        return subprocess.check_output(list(map(str, args)), text=True, encoding='utf8', **kwargs).strip()
    except subprocess.CalledProcessError as error:
        print(error.output, file=sys.stderr)
        raise


def digest(path: Path) -> str:
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def write_json(path: Path, value: object) -> None:
    path.write_text(json.dumps(value, indent=2) + '\n', encoding='utf8')


def version() -> str:
    value = tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf8'))['package']['version']
    if not re.fullmatch(r'\d+\.\d+\.\d+', value):
        raise ValueError('Expected a numeric Cargo release version')
    lock = tomllib.loads((ROOT / 'Cargo.lock').read_text(encoding='utf8'))
    packages = [p['version'] for p in lock['package'] if p['name'] == 'places']
    changelog = re.search(r'^## (\S+) — (?:Unreleased|\d{4}-\d{2}-\d{2})$',
                          (ROOT / 'CHANGELOG.md').read_text(encoding='utf8'), re.M)
    inventory = json.loads((ROOT / 'release/release-projects.json').read_text(encoding='utf8'))
    if packages != [value] or not changelog or changelog[1] != value or inventory['version'] != value:
        raise ValueError('Cargo.lock, changelog and map inventory must match Cargo.toml')
    return value


def identity() -> dict:
    commit = run('git', 'rev-parse', 'HEAD', cwd=ROOT)
    if commit != os.environ['GITHUB_SHA'] or run('git', 'status', '--porcelain', '--untracked-files=no', cwd=ROOT):
        raise ValueError('Expected an unchanged checkout of the exact workflow revision')
    return dict(version=version(), source_commit=commit,
                repository=os.environ['GITHUB_REPOSITORY'], run_id=os.environ['GITHUB_RUN_ID'])


def api(endpoint: str) -> object:
    return json.loads(run('gh', 'api', endpoint))


def verify_tag(info: dict) -> str:
    """Require the explicit tag to still resolve to the built checkout."""
    tag = f"v{info['version']}"
    if os.environ.get('GITHUB_REF') != f'refs/tags/{tag}':
        raise ValueError(f'Upload requires running this workflow on the existing {tag} tag')
    repo = info['repository']
    encoded = urllib.parse.quote(tag, safe='')
    commit = api(f'repos/{repo}/commits/{encoded}')
    if commit['sha'] != info['source_commit']:
        raise ValueError('Release tag moved or does not match the compiled source')
    return tag


def destination(info: dict) -> dict:
    """Discover drafts with the upload job's push access, including older pages."""
    tag = verify_tag(info)
    # The by-tag endpoint is documented for published releases. The list endpoint
    # includes drafts for callers with push access; build tokens stay read-only.
    matches = []
    page = 1
    while True:
        releases = api(f"repos/{info['repository']}/releases?per_page=100&page={page}")
        matches.extend(release for release in releases if release['tag_name'] == tag)
        if len(releases) < 100:
            break
        page += 1
    if len(matches) != 1:
        raise ValueError('Expected exactly one accessible release for the selected tag')
    release = matches[0]
    if not release['draft'] or release.get('immutable', False):
        raise ValueError('Target must be an existing mutable draft release; published releases are untouched')
    return release


def preflight() -> None:
    info = identity()
    if os.environ.get('VERIFY_TAG') == 'true':
        verify_tag(info)
    with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf8') as stream:
        stream.write(f"version={info['version']}\n")
    print(json.dumps(info, indent=2))


def archive_payload(stage: Path, archive: Path, *, platform: str, product: str | None = None) -> None:
    """Preserve executable modes and reject invalid payload paths."""
    files = {}
    scope = stage
    if product is not None:
        target, directory, launcher, _ = PRODUCTS[product]
        if target != platform:
            raise ValueError(f'{product} is not a {platform} product')
        scope = stage / directory
        if scope.is_symlink() or not scope.is_dir() or not (scope / launcher).is_file():
            raise ValueError(f'{product} archive must contain {directory}/{launcher}')
    for path in sorted(scope.rglob('*')):
        if path.is_symlink():
            raise ValueError(f'Unexpected payload symlink: {path}')
        if path.is_file():
            files[path.relative_to(stage).as_posix()] = path
    if platform == 'Windows' and 'Places/places.exe' not in files:
        raise ValueError('Windows archive must contain Places/places.exe')

    with zipfile.ZipFile(archive, 'x', zipfile.ZIP_DEFLATED, compresslevel=6) as output:
        for name, path in files.items():
            output.write(path, name)
    with zipfile.ZipFile(archive) as check:
        bad = check.testzip()
        if bad:
            raise ValueError(f'Archive CRC failure: {bad}')


def macos_sign(app: Path) -> str:
    names = ('PLACES_MACOS_P12', 'PLACES_MACOS_P12_PASSWORD', 'PLACES_MACOS_IDENTITY',
             'PLACES_NOTARY_APPLE_ID', 'PLACES_NOTARY_PASSWORD', 'PLACES_NOTARY_TEAM_ID')
    settings = {name: os.environ.get(name, '') for name in names}
    if not any(settings.values()):
        return 'ad-hoc; not notarized'
    if not all(settings.values()):
        raise ValueError('Notarization needs all six configured macOS signing secrets')
    if os.environ.get('GITHUB_REF') != f'refs/tags/v{version()}':
        raise ValueError('Developer ID signing is limited to the matching release tag')
    # A single disposable keychain isolates CI signing from other identities.
    with tempfile.TemporaryDirectory(prefix='places-sign-') as scratch:
        work = Path(scratch)
        keychain = work / 'ci.keychain-db'
        certificate = work / 'certificate.p12'
        certificate.write_bytes(base64.b64decode(settings['PLACES_MACOS_P12'], validate=True))
        certificate.chmod(0o600)
        password = os.urandom(32).hex()
        # Keep commands that contain secrets out of errors and runner logs.
        subprocess.run(['security', 'create-keychain', '-p', password, keychain],
                       check=True, capture_output=True)
        failure = False
        try:
            for args in (
                ['security', 'unlock-keychain', '-p', password, keychain],
                ['security', 'import', certificate, '-k', keychain, '-P',
                 settings['PLACES_MACOS_P12_PASSWORD'], '-T', '/usr/bin/codesign'],
                ['security', 'set-key-partition-list', '-S', 'apple-tool:,apple:',
                 '-s', '-k', password, keychain],
            ):
                subprocess.run(args, check=True, capture_output=True)
            identity = settings['PLACES_MACOS_IDENTITY']
            if not identity.startswith('Developer ID Application:'):
                raise ValueError('Expected an Apple Developer ID Application identity')
            nested = sorted((app / 'Contents/MacOS').iterdir())
            nested.extend(sorted((app / 'Contents/Frameworks').glob('*.dylib')))
            receipt = app / 'Contents/Resources/MACOS_RUNTIME.json'
            write_json(receipt, json.loads(receipt.read_text(encoding='utf8'))
                       | {'signing': 'Developer ID; notarized and stapled'})
            for code in [*nested, app]:
                run('codesign', '--force', '--timestamp', '--options', 'runtime',
                    '--keychain', keychain, '--sign', identity, code)
            run('codesign', '--verify', '--deep', '--strict', app)
            candidate = work / 'Places-notary.zip'
            run('ditto', '-c', '-k', '--keepParent', app, candidate)
            submitted = subprocess.run(
                ['xcrun', 'notarytool', 'submit', candidate, '--wait', '--timeout', '30m',
                 '--output-format', 'json', '--apple-id', settings['PLACES_NOTARY_APPLE_ID'],
                 '--password', settings['PLACES_NOTARY_PASSWORD'],
                 '--team-id', settings['PLACES_NOTARY_TEAM_ID']],
                check=False, capture_output=True, text=True)
            if submitted.returncode or json.loads(submitted.stdout).get('status') != 'Accepted':
                raise ValueError('Apple did not accept notarization; refusing to ship the app')
            run('xcrun', 'stapler', 'staple', app)
            run('xcrun', 'stapler', 'validate', app)
        except subprocess.CalledProcessError:
            failure = True
        finally:
            subprocess.run(['security', 'delete-keychain', keychain],
                           check=False, capture_output=True)
        if failure:
            raise ValueError('Developer ID signing or stapling failed; refusing to ship the app')
    return 'Developer ID; notarized and stapled'


def verify_windows_icons(installed: Path) -> None:
    """MSVC preserves the group and PNG payloads of our checked-in .res file."""
    source = (ROOT / 'release/places-windows-icon.res').read_bytes()
    records = []
    offset = 0
    while offset < len(source):
        size, header = struct.unpack_from('<II', source, offset)
        if header < 8 or offset + header + size > len(source):
            raise ValueError('Malformed native Windows icon resource')
        offset += header
        if size:
            records.append(source[offset:offset + size])
        offset += (size + 3) & ~3
    if len(records) < 3 or struct.unpack_from('<HHH', records[-1]) != (0, 1, len(records) - 1):
        raise ValueError('Expected a multi-resolution Windows icon group')
    for launcher in ('places.exe', 'places-editor.exe'):
        binary = (installed / launcher).read_bytes()
        if not all(record in binary for record in records):
            raise ValueError(f'Missing native Places icon resources in {launcher}')


def verify_install(archive: Path, directory: str, signing: str) -> None:
    """Exercise exactly the delivered ZIP, away from source resources and build paths."""
    with tempfile.TemporaryDirectory(prefix='Places fresh install ') as extracted:
        root = Path(extracted)
        installed = root / directory
        with zipfile.ZipFile(archive) as payload:
            members = set()
            for entry in payload.infolist():
                path = PurePosixPath(entry.filename)
                key = path.as_posix().casefold()
                if (not path.parts or path.parts[0] not in (directory, '__MACOSX')
                        or '..' in path.parts or '\\' in entry.filename or ':' in entry.filename
                        or path.as_posix() != entry.filename.removesuffix('/') or key in members
                        or '/assets/shared/menu/' in key + '/'
                        or stat.S_ISLNK(entry.external_attr >> 16)):
                    raise ValueError(f'Unexpected application archive member: {entry.filename}')
                members.add(key)
            if os.name == 'nt':
                payload.extractall(root)
        if os.name == 'nt':
            resources = installed
            verify_windows_icons(installed)
            for name in ('Start Here.txt', 'SDL3.dll', 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll'):
                if not (installed / name).is_file():
                    raise ValueError(f'Missing Windows runtime file: {name}')
        else:
            run('ditto', '-x', '-k', archive, root)
            run('codesign', '--verify', '--deep', '--strict', installed)
            if signing == 'Developer ID; notarized and stapled':
                run('xcrun', 'stapler', 'validate', installed)
            resources = installed / 'Contents/Resources'
            plist = plistlib.loads((installed / 'Contents/Info.plist').read_bytes())
            if plist.get('CFBundleExecutable') != 'places' or plist.get('CFBundleIconFile') != 'Places.icns':
                raise ValueError('Invalid application launcher or icon')
            if digest(resources / 'Places.icns') != digest(ROOT / 'release/places-macos-icon.icns'):
                raise ValueError('Bundled Mac icon differs from the approved artwork')
            run('iconutil', '-c', 'iconset', resources / 'Places.icns', '-o', root / 'Places.iconset')
        for name in ('LICENSE', 'THIRD_PARTY_LICENSES.txt', 'SDL3-LICENSE.txt', 'assets/catalog.json'):
            if not (resources / name).is_file():
                raise ValueError(f'Missing packaged resource: {name}')
        if any(installed.rglob('*.placesmap')):
            raise ValueError('The desktop ZIP must contain no gameplay maps')
        print(f'Checking extracted {directory} and native icons at {root}')
        smoke_payload(installed)


def package() -> None:
    if os.environ.get('GITHUB_ACTIONS') != 'true':
        raise ValueError('Package stage is for disposable hosted checkouts; use the ordinary local packagers')
    platform = os.environ['RELEASE_PLATFORM']
    if platform not in PLATFORMS or sys.platform != ('win32' if platform == 'Windows' else 'darwin'):
        raise ValueError('Wrong native packaging host')
    info = identity()
    uploads = OUTPUT / 'uploads'
    uploads.mkdir(parents=True, exist_ok=True)
    stage = OUTPUT / 'stage' if os.name == 'nt' else ROOT / 'target/local-app'
    suffix = '.exe' if os.name == 'nt' else ''
    editor = ROOT / f'target/release/places-editor{suffix}'
    if os.name == 'nt':
        runtime = Path(os.environ['PLACES_WINDOWS_RUNTIME'])
        # windows-deps.ps1 adds the staged SDL runtime to PATH.
    run(sys.executable, ROOT / 'tests/release_luau.py', '--editor', editor)
    signing = 'unsigned'
    if os.name == 'nt':
        run(sys.executable, ROOT / 'release/package-windows.py', stage, '--with-editor',
            '--runtime-dir', runtime, '--sdl-license', runtime / 'SDL3-LICENSE.txt')
    else:
        signing = macos_sign(stage / 'Places.app')
        run('codesign', '--verify', '--deep', '--strict', stage / 'Places.app')
    rust = run('rustc', '-Vv')
    for product, (target, directory, _, layout) in PRODUCTS.items():
        if target != platform:
            continue
        archive = uploads / f"Places-{info['version']}-{product}.zip"
        if signing == 'Developer ID; notarized and stapled':
            run('ditto', '-c', '-k', '--keepParent', stage / directory, archive)
            with zipfile.ZipFile(archive) as archived:
                if archived.testzip():
                    raise ValueError('Signed release archive failed CRC verification')
        else:
            archive_payload(stage, archive, platform=platform, product=product)
        verify_install(archive, directory, signing)
        record = dict(**info, platform=platform, layout=layout, archive=archive.name,
                      bytes=archive.stat().st_size, sha256=digest(archive), rust=rust,
                      gameplay_maps_included=False,
                      signing=signing,
                      native_gui_tested=False, runner_image=os.environ.get('ImageVersion'),
                      rustflags=os.environ.get('RUSTFLAGS', ''))
        write_json(uploads / f'{product}.json', record)
        print(json.dumps(record, indent=2))


def verify_artifacts(folder: Path, info: dict) -> list[dict]:
    records = []
    expected = set()
    for product, (platform, _, _, layout) in PRODUCTS.items():
        record = json.loads((folder / f'{product}.json').read_text(encoding='utf8'))
        name = f"Places-{info['version']}-{product}.zip"
        for key in ('version', 'source_commit', 'repository', 'run_id'):
            if record[key] != info[key]:
                raise ValueError(f'{platform}: artifact {key} differs from this run')
        if record['platform'] != platform or record['layout'] != layout or record['archive'] != name:
            raise ValueError('Unexpected artifact name/platform/layout')
        path = folder / name
        if path.is_symlink() or digest(path) != record['sha256'] or path.stat().st_size != record['bytes']:
            raise ValueError(f'Artifact integrity failure: {name}')
        expected.update((name, f'{product}.json'))
        records.append(record)
    if {p.name for p in folder.iterdir()} != expected:
        raise ValueError('Unexpected/missing files in downloaded artifact set')
    return records


def verify() -> None:
    info = identity()
    records = verify_artifacts(OUTPUT / 'uploads', info)
    for record in records:
        print(f"{record['archive']}  {record['sha256']}  {record['source_commit']}  {record['signing']}")
    # Build receipts verify filenames and signing, never public availability.
    with open(os.environ['GITHUB_STEP_SUMMARY'], 'a', encoding='utf8') as summary:
        print('### Release notes preview', file=summary)
        for record in records:
            label = 'Mac (Apple silicon)' if record['layout'] == 'app' else 'Windows x64'
            print(f"- {label} — `{record['archive']}` — {record['signing']}", file=summary)
        print('\nEach ZIP includes Places and Places Editor. Extract it and open Places. '
              'Choose **Build/Edit Levels** to create a map. '
              'Places Editor includes the map compiler.', file=summary)
        print('\nFor each demo, choose **Explore → Import file** and select the intact `.placesmap`.', file=summary)
        print('\n### Before publication', file=summary)
        print('Link the two applications first. Add one direct `.placesmap` link per approved demo '
              'only after checking its exact asset name, native thumbnails and imported cards. '
              'Keep README downloads on the published release until the new files are available.', file=summary)


def upload_plan(records: list[dict], assets: list[dict]) -> list[str]:
    """Validate every collision before uploading anything. Resume identical bytes only."""
    existing = {asset['name']: asset for asset in assets}
    pending = []
    for record in records:
        previous = existing.get(record['name'])
        if previous:
            if (previous.get('digest') != f"sha256:{record['sha256']}"
                    or previous['size'] != record['bytes'] or previous.get('state') != 'uploaded'):
                raise ValueError(f"Existing release asset differs; refusing replacement: {record['name']}")
        else:
            pending.append(record['name'])
    return pending


def check_map(path: Path, editor: Path, assets: Path) -> None:
    """Check an explicitly selected release map without packaging or uploading it."""
    if path.suffix != '.placesmap' or path.is_symlink() or not path.is_file():
        raise ValueError('Select a regular .placesmap file')
    identity_before = archive_path_identity(path)
    report = json.loads(run(editor, 'compile', 'validate', path, '--asset-root', assets, '--json'))
    if not report['dependencies_intact']:
        raise ValueError('Release map dependencies are not intact')
    if archive_path_identity(path) != identity_before:
        raise ValueError('Release map changed during validation')
    with PackageZip(path, editor=editor) as archive:
        records = set(archive.namelist())
        if 'project.json' not in records:
            raise ValueError('Use a project export with an embedded thumbnail, not a raw level export')
        project = json.loads(archive.read('project.json'))
        document = project['project']
        pictures = set()
        for level in document['levels']:
            picture = level.get('thumbnail')
            if not picture and level['id'] == document['entry_level']:
                picture = document.get('thumbnail')
            if not picture or picture not in project['sources']:
                raise ValueError(f'Missing thumbnail for release map level {level["id"]}')
            # Native validation checks each source's bytes, declared role and PNG
            # constraints. Compare the content hash even if record suffixes differ.
            record = project['sources'][picture]
            match = re.fullmatch(r'blobs/([a-fA-F0-9]{64})\.[^/]+', record)
            if not match or record not in records:
                raise ValueError(f'Invalid thumbnail record for release map level {level["id"]}')
            key = match[1].lower()
            if key in pictures:
                raise ValueError(f'Reused thumbnail for release map level {level["id"]}')
            pictures.add(key)
            print(f'{level["id"]}: {picture} ({key})')
        archive.verify_source_identity()
    checksum = digest(path)
    if archive_path_identity(path) != identity_before:
        raise ValueError('Release map changed during thumbnail review')
    print(f'{path.name}: {len(pictures)} thumbnail(s), SHA-256 {checksum}')
    print('Verify the actual in-game shot for each level on its imported Explore card.')


def upload() -> None:
    info = identity()
    release = destination(info)
    folder = OUTPUT / 'uploads'
    records = verify_artifacts(folder, info)
    # Receipts stay in the workflow artifacts, not on the public release page.
    names = [r['archive'] for r in records]
    checks = [dict(name=n, sha256=digest(folder / n), bytes=(folder / n).stat().st_size) for n in names]
    assets = json.loads(run('gh', 'api', '--paginate', '--slurp',
                           f"repos/{info['repository']}/releases/{release['id']}/assets?per_page=100"))
    pending = upload_plan(checks, [a for page in assets for a in page])
    for name in pending:
        current = destination(info)
        if current['id'] != release['id']:
            raise ValueError('Destination release changed during upload')
        # No --clobber: concurrent uploads fail rather than replace anyone's asset.
        run('gh', 'release', 'upload', f"v{info['version']}", folder / name,
            '--repo', info['repository'])
    assets = json.loads(run('gh', 'api', '--paginate', '--slurp',
                           f"repos/{info['repository']}/releases/{release['id']}/assets?per_page=100"))
    if upload_plan(checks, [a for page in assets for a in page]):
        raise ValueError('Upload verification found missing release assets')
    print(f"Uploaded {len(pending)} assets to draft v{info['version']}; draft remains unpublished")


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('command', choices=['preflight', 'package', 'verify', 'upload', 'check-map'])
    parser.add_argument('map', nargs='?', type=Path)
    parser.add_argument('--editor', type=Path, default=ROOT / (
        'target/release/places-editor.exe' if os.name == 'nt' else 'target/release/places-editor'))
    parser.add_argument('--asset-root', type=Path, default=ROOT / 'assets')
    args = parser.parse_args()
    if (args.command == 'check-map') != (args.map is not None):
        parser.error('check-map needs exactly one .placesmap filename')
    try:
        if args.command == 'check-map':
            check_map(args.map, args.editor.resolve(strict=True), args.asset_root)
        else:
            {'preflight': preflight, 'package': package, 'verify': verify, 'upload': upload}[args.command]()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        raise SystemExit(f'hosted release: {error}') from error
