#!/usr/bin/env python3
"""Verify authored sources or an existing desktop install without building maps."""
from __future__ import annotations

import argparse
import json
import mmap
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from export_maps import verify_frontend

ROOT = Path(__file__).resolve().parents[1]
SUFFIX = '.exe' if os.name == 'nt' else ''


def run(command, *, cwd: Path, env: dict[str, str]) -> str:
    result = subprocess.run(command, cwd=cwd, env=env, encoding='utf-8',
                            capture_output=True, check=False)
    if result.returncode:
        detail = '\n'.join(output.strip() for output in (result.stdout, result.stderr) if output.strip())
        raise ValueError(f'{result.args[0]} exited {result.returncode}: {detail}')
    return result.stdout


def isolated(scratch: Path) -> dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith('PLACES_')}
    env.update(PLACES_STATE_ROOT=str(scratch), PLACES_CONFIG_ROOT=str(scratch / 'config'),
               PLACES_CACHE_ROOT=str(scratch / 'cache'))
    return env


def check_sources(editor: Path, assets: Path) -> None:
    """Use the production Luau/check-project gate for every shipped editor source."""
    inventory = json.loads((ROOT / 'release/release-projects.json').read_text(encoding='utf-8'))
    project_root = (ROOT / 'maps/projects').resolve()
    projects = [(ROOT / row['source']).resolve(strict=True) for row in inventory['projects']]
    if not projects or any(not project.is_relative_to(project_root) for project in projects):
        raise ValueError('Release inventory must name projects inside the checkout')
    with tempfile.TemporaryDirectory(prefix='places-desktop-source-') as temporary:
        scratch = Path(temporary)
        command = [sys.executable, ROOT / 'tests/release_luau.py', '--editor', editor,
                   '--asset-root', assets]
        for project in projects:
            command.extend(('--project', project))
        print(run(command, cwd=scratch, env=isolated(scratch)).strip())
        for project in projects:
            print(f'Source validated without changes: {project.relative_to(ROOT)}')


def verify_launchers(payload: Path, binaries: Path) -> None:
    """Inspect the staged bytes before invoking either packaged executable."""
    expected = {'places' + SUFFIX, 'places-editor' + SUFFIX}
    actual = {path.name for path in binaries.iterdir() if path.is_file() and (
        payload.suffix == '.app' or path.name.startswith('places') or path.suffix.lower() == '.exe')}
    if actual != expected:
        raise ValueError(f'Unexpected desktop launchers: {sorted(actual ^ expected)}')
    for path in payload.rglob('*'):
        if path.suffix.lower() in {'.dsym', '.pdb', '.dwp', '.dwo', '.debug', '.remap'}:
            raise ValueError(f'Debug or remapping data in delivery: {path.relative_to(payload)}')
    # A relocated bundle must not expose the build checkout or the builder's home.
    # Check native, slash-normalized and Windows wide string representations.
    prefixes = {str(path) + os.sep for path in (ROOT, Path.home()) if path.parent != path}
    prefixes.update(path.replace('\\', '/') for path in list(prefixes))
    markers = {path.encode(encoding) for path in prefixes for encoding in ('utf-8', 'utf-16le')}
    for name in expected:
        binary = binaries / name
        if binary.is_symlink():
            raise ValueError(f'Redirected desktop launcher: {name}')
        with binary.open('rb') as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as data:
            if any(data.find(marker) >= 0 for marker in markers):
                raise ValueError(f'Absolute build path embedded in {name}')


def smoke_payload(payload: Path, *, with_tools: bool = True) -> None:
    """Exercise the packaged CLIs outside the checkout with no asset override."""
    payload = payload.resolve(strict=True)
    if payload.suffix == '.app':
        resources = payload / 'Contents/Resources/assets'
        binaries = payload / 'Contents/MacOS'
    else:
        resources = payload / 'assets'
        binaries = payload
    verify_frontend(resources)
    guides = ('INSTALLATION.md', 'EDITOR.md', 'MAP_COMPILER.md') if with_tools else ('INSTALLATION.md',)
    for name in guides:
        guide = resources.parent / 'docs' / name
        if guide.is_symlink() or not guide.is_file() or not guide.stat().st_size:
            raise ValueError(f'Missing desktop guide: docs/{name}')
    if with_tools:
        verify_launchers(payload, binaries)
    with tempfile.TemporaryDirectory(prefix='Places desktop install ') as temporary:
        scratch = Path(temporary)
        env = isolated(scratch)
        game = binaries / ('places' + SUFFIX)
        paths = run([game, '--paths'], cwd=scratch, env=env)
        # Windows can report the same directory with a verbatim-path prefix.
        if not Path(json.loads(paths)['assets']).samefile(resources):
            raise ValueError(f'Player did not discover installed assets at {resources}')
        commands = [('places', '--list-levels')]
        if with_tools:
            commands += [('places-editor', '--help'), ('places-editor', 'compile', '--help')]
        for name, *arguments in commands:
            run([binaries / (name + SUFFIX), *arguments], cwd=scratch, env=env)
            print(f'Installed {name} {" ".join(arguments)} passed')


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    profiles = parser.add_subparsers(dest='profile', required=True)
    source = profiles.add_parser('source', help='Validate the maintained projects and production Luau boundary')
    source.add_argument('--editor', type=Path, default=ROOT / 'target/release' / ('places-editor' + SUFFIX))
    source.add_argument('--asset-root', type=Path, default=ROOT / 'assets')
    install = profiles.add_parser('install', help='Smoke-test the installed app or flat payload without using source assets')
    install.add_argument('payload', type=Path)
    install.add_argument('--game-only', action='store_true', help='Check the game without requiring authoring binaries')
    args = parser.parse_args()
    if args.profile == 'source':
        check_sources(args.editor.resolve(strict=True), args.asset_root.resolve(strict=True))
    else:
        smoke_payload(args.payload, with_tools=not args.game_only)


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, KeyError) as error:
        raise SystemExit(f'verify_desktop.py: {error}') from error
