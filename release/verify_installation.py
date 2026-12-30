#!/usr/bin/env python3
"""Explicit native path/import acceptance using a tiny existing project/package.

Copies an installation into a fresh evidence folder before changing permissions
or simulating missing files. Never launches through a desktop app handler.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys

from export_maps import stage_asset, verify_frontend


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def verify(installation: Path, project: Path, package: Path, output: Path) -> None:
    if any(output.is_relative_to(source_dir) for source_dir in (installation, project)):
        raise ValueError('Choose an evidence directory outside the installation and project')
    output.mkdir(parents=True, exist_ok=True)
    work = output / 'cases'
    work.mkdir()  # Never reuse, overwrite or remove an earlier acceptance run.
    app = installation.suffix == '.app'
    installed = work / ('Installed Places ü.app' if app else 'Installed Places ü')
    shutil.copytree(installation, installed)
    binaries = installed / 'Contents/MacOS' if app else installed
    resources = installed / 'Contents/Resources' if app else installed
    assets = resources / 'assets'
    verify_frontend(assets)
    player = binaries / ('places.exe' if sys.platform == 'win32' else 'places')
    editor = binaries / ('places-editor.exe' if sys.platform == 'win32' else 'places-editor')
    state = work / 'User Data ü'
    launch = work / 'empty launch'
    launch.mkdir()
    other_launch = work / 'another launch'
    other_launch.mkdir()
    source = work / 'project'
    shutil.copytree(project, source, ignore=shutil.ignore_patterns('packages', 'native-state', '*.placesmap'))
    incoming = work / 'incoming'
    incoming.mkdir()
    original = incoming / package.name
    shutil.copyfile(package, original)
    base = {key: value for key, value in os.environ.items() if not key.startswith('PLACES_')}
    base.pop('SDL_VIDEODRIVER', None)
    base['PLACES_STATE_ROOT'] = str(state)
    checks = []

    def run(label, args, *, changes=None, cwd=launch, expected=0, native=False, expected_level=None):
        environment = {**base, **(changes or {})}
        if native:
            # Use wall-clock actions after the actual world is ready. A fast
            # menu can render several frames before an import keypress runs.
            steps = json.loads(Path(environment['PLACES_BENCH_ACTIONS']).read_text()) if environment.get('PLACES_BENCH_ACTIONS') else []
            if expected_level is None:
                expected_level = environment.get('PLACES_LEVEL')
            if expected_level == '':
                expected_level = None
            anchor = 'ready:' + expected_level if expected_level else 'checkpoint:main_menu'
            steps.extend([
                {'after': anchor, 'delay_ms': 1400, 'action': {'kind': 'checkpoint', 'name': label}},
                {'after': anchor, 'delay_ms': 1500, 'action': {'kind': 'capture', 'name': label}},
                {'after': anchor, 'delay_ms': 2000, 'action': {'kind': 'quit'}},
            ])
            actions_file = output / (label + '-actions.json')
            actions_file.write_text(json.dumps(steps))
            environment.update({'PLACES_BENCH': '1', 'PLACES_BENCH_FRAMES': '0',
                                'PLACES_BENCH_ACTIONS': str(actions_file), 'PLACES_VERBOSE': '1',
                                'PLACES_LOAD_TRACE': str(output / (label + '-trace.jsonl'))})
        result = subprocess.run(list(map(str, args)), cwd=cwd, env=environment,
                                text=True, capture_output=True, timeout=120, check=False)
        (output / (label + '.log')).write_text(result.stdout + result.stderr)
        assert result.returncode == expected, (label, result.returncode, result.stderr)
        if native:
            captured = Path(environment['PLACES_STATE_ROOT']) / (label + '.png')
            assert captured.is_file(), (label, 'missing native capture')
            shutil.copyfile(captured, output / (label + '.png'))
            assert 'fatal device error' not in result.stdout + result.stderr
            rows = [json.loads(line) for line in (output / (label + '-trace.jsonl')).read_text().splitlines()]
            ready = [json.loads(row['detail']) for row in rows if row['event'] == 'checkpoint:' + label]
            assert ready and ready[-1]['current_level_id'] == expected_level, (label, 'world did not commit')
            assert ready[-1]['renderer_level_id'] == expected_level, (label, 'renderer has wrong world')
            if expected_level:
                assert any(row['event'] == 'present' and row['detail'] == 'ready' for row in rows), (label, 'world was not presented')
            else:
                assert any(row['event'] == 'menu_ready' for row in rows), (label, 'main menu was not presented')
        checks.append({'check': label, 'exit_code': result.returncode})
        return result

    try:
        paths = json.loads(run('paths-empty', [player, '--paths']).stdout)
        assert Path(paths['assets']).samefile(assets)
        assert Path(paths['data']) == state
        for key in ('levels', 'import', 'projects', 'cache', 'saves'):
            assert Path(paths[key]).is_dir()
        assert run('empty-discovery', [player, '--list-levels']).stdout == ''
        run('native-ordinary-menu', [player], native=True)
        run('native-empty-explore', [player], changes={'PLACES_SCREEN': 'explore'}, native=True)
        settings = state / 'settings.json'
        saved_settings = settings.read_bytes()
        saves = Path(paths['saves']).resolve(strict=True)
        if not saves.is_relative_to(state):
            raise ValueError('The installed player did not isolate saves under the acceptance directory')
        save_file = saves / 'preservation-probe.save'
        save_file.write_bytes(b'user save data must survive first-run initialization\n')
        saved_data = save_file.read_bytes()
        run('paths-overrides', [player, '--paths'], changes={
            'PLACES_ASSET_ROOT': str(resources), 'PLACES_CONFIG_ROOT': str(work / 'Config ü'),
            'PLACES_CACHE_ROOT': str(work / 'Cache ü')})
        assert json.loads((output / 'paths-overrides.log').read_text())['config'] == str(work / 'Config ü')
        run('bad-asset-override', [player, '--paths'], changes={'PLACES_ASSET_ROOT': str(work / 'absent-assets')}, expected=1)
        run('empty-state-override', [player, '--paths'], changes={'PLACES_STATE_ROOT': ''}, expected=1)
        obstruction = work / 'state-is-file'
        obstruction.write_text('keep')
        run('invalid-user-root', [player, '--paths'], changes={'PLACES_STATE_ROOT': str(obstruction)}, expected=1)
        run('assets-as-user-root', [player, '--paths'], changes={'PLACES_STATE_ROOT': str(assets)}, expected=1)
        run('compiler-explicit-precedence', [editor, 'compile', 'validate', original, '--asset-root', assets, '--json'],
            changes={'PLACES_ASSET_ROOT': str(work / 'absent-assets')})
        run('compiler-invalid-explicit', [editor, 'compile', 'validate', original, '--asset-root', work / 'absent-assets'], expected=1)
        built = work / 'new-output.placesmap'
        run('installed-compiler-project', [editor, 'compile', 'build', source, '--out', built,
                                           '--workers', '2', '--progress', 'off', '--json'])
        run('installed-compiler-verify', [editor, 'compile', 'verify', source, '--package', built, '--require-current', '--json'])
        shutil.copyfile(original, state / 'import' / original.name)
        actions = work / 'import-actions.json'
        actions.write_text(json.dumps([
            {'after': 'checkpoint:main_menu', 'delay_ms': 250, 'action': {'kind': 'key', 'key': 'Return', 'pressed': True}},
            {'after': 'checkpoint:main_menu', 'delay_ms': 300, 'action': {'kind': 'key', 'key': 'Return', 'pressed': False}},
        ]))
        run('native-inbox-import', [player], changes={'PLACES_SCREEN': 'explore', 'PLACES_BENCH_ACTIONS': str(actions)}, native=True)
        assert (state / 'levels' / original.name).is_file()
        run('import-initial', [player, '--import', original])
        installed_map = state / 'levels' / original.name
        imported_hash = digest(installed_map)
        run('import-repeat', [player, '--import', original])
        assert digest(installed_map) == imported_hash
        duplicate = incoming / 'duplicate.placesmap'
        shutil.copyfile(original, duplicate)
        run('import-identical-renamed', [player, '--import', duplicate])
        assert not (state / 'levels' / duplicate.name).exists(), 'identical import must reuse its stable owner'
        assert digest(installed_map) == imported_hash, 'renamed import must preserve installed bytes'
        original.write_bytes(b'not a package')
        run('import-corrupt-preserves', [player, '--import', original], expected=1)
        assert digest(installed_map) == imported_hash
        shutil.copyfile(package, original)
        discovery = run('restart-other-cwd', [player, '--list-levels'], cwd=other_launch).stdout
        level_id = discovery.split('\t')[0]
        assert str(installed_map) in discovery
        run('native-imported-play', [player], changes={'PLACES_LEVEL': level_id}, cwd=other_launch, native=True)
        return_actions = work / 'return-actions.json'
        return_actions.write_text(json.dumps([
            {'after': 'ready:' + level_id, 'delay_ms': 250, 'action': {'kind': 'escape'}},
            *[{'after': 'ready:' + level_id, 'delay_ms': delay, 'action': {'kind': 'key', 'key': key, 'pressed': pressed}}
              for delay, key, pressed in [(400, 'Down', True), (450, 'Down', False), (550, 'Down', True), (600, 'Down', False), (750, 'Return', True), (800, 'Return', False)]],
        ]))
        # Ready anchor changes to the menu after the authored return commits.
        run('native-return-menu', [player], changes={'PLACES_LEVEL': level_id,
            'PLACES_BENCH_ACTIONS': str(return_actions)}, native=True, expected_level='')
        run('native-play-after-return', [player], changes={'PLACES_LEVEL': level_id}, native=True)
        assert settings.read_bytes() == saved_settings
        assert save_file.read_bytes() == saved_data
        assert not list((state / 'levels').glob('*.partial*'))
        assert not (launch / 'settings.json').exists()
        assert not (installed / 'settings.json').exists()
        # Remove one dependency in our private copy; restoration happens even
        # on failure. Existing user maps must remain untouched after rejection.
        catalog = json.loads((assets / 'catalog.json').read_text(encoding='utf-8'))
        chair_resource = next(asset['model'] for asset in catalog['assets'] if asset['id'] == 'core:chair')
        missing = stage_asset(assets, chair_resource)
        backup = work / 'chair.glb.saved'
        missing.rename(backup)
        try:
            run('missing-required-model', [player, '--paths'], expected=1)
            rejected = run('missing-dependency-validation', [editor, 'compile', 'validate', original, '--json'])
            dependency_report = json.loads(rejected.stdout)
            assert not dependency_report['dependencies_intact']
            assert any(chair_resource in warning for warning in dependency_report['warnings'])
            assert digest(installed_map) == imported_hash
        finally:
            backup.rename(missing)
        bare = work / 'bare-binary'
        if app:
            bare = bare / 'Contents/MacOS'
        bare.mkdir(parents=True)
        shutil.copyfile(player, bare / player.name)
        (bare / player.name).chmod(player.stat().st_mode)
        # Keep the relocated macOS loader dependency so this case reaches
        # Places' missing-assets error, rather than failing in dyld first.
        if app:
            shutil.copytree(installed / 'Contents/Frameworks', bare.parent / 'Frameworks')
        elif (installed / 'lib').is_dir():
            shutil.copytree(installed / 'lib', bare / 'lib')
        elif os.name == 'nt':
            for library in installed.glob('*.dll'):
                shutil.copyfile(library, bare / library.name)
        run('missing-resource-payload', [bare / player.name, '--paths'], expected=1)
        if os.name == 'posix':
            owned = [installed, *installed.rglob('*')]
            modes = {path: stat.S_IMODE(path.stat().st_mode) for path in owned}
            try:
                for path, mode in modes.items():
                    path.chmod(mode & ~0o222)
                run('readonly-install-discovery', [player, '--list-levels'])
                run('native-readonly-install', [player], changes={'PLACES_LEVEL': level_id}, native=True)
                fresh_state = work / 'Readonly Install First Run ü'
                run('native-readonly-first-run', [player], cwd=installed, changes={
                    'PLACES_STATE_ROOT': str(fresh_state), 'PLACES_SCREEN': 'explore'}, native=True)
                fresh_paths = json.loads(run('readonly-first-run-paths', [player, '--paths'], cwd=installed,
                    changes={'PLACES_STATE_ROOT': str(fresh_state)}).stdout)
                assert (fresh_state / 'settings.json').is_file()
                for key in ('levels', 'import', 'projects', 'cache', 'saves'):
                    assert Path(fresh_paths[key]).is_dir()
                readonly = work / 'readonly-user'
                readonly.mkdir(mode=0o555)
                try:
                    run('unwritable-user-root', [player, '--paths'], changes={'PLACES_STATE_ROOT': str(readonly)}, expected=1)
                finally:
                    readonly.chmod(0o755)
            finally:
                for path, mode in modes.items():
                    path.chmod(mode)
        summary = {'platform': sys.platform, 'checks': checks,
                   'installation': str(installed), 'state': str(state),
                   'package_sha256': imported_hash, 'settings_preserved': True,
                   'save_file_preserved': True,
                   'limitations': ['uses isolated user storage and does not check default platform locations',
                                   'system frameworks remain OS-provided; no clean-OS installer acceptance',
                                   'no Windows/Linux native, installer/signing or performance acceptance']}
        (output / 'installation-summary.json').write_text(json.dumps(summary, indent=2) + '\n')
        print(json.dumps(summary, indent=2))
    except BaseException:
        (output / 'completed-checks.json').write_text(json.dumps(checks, indent=2) + '\n')
        raise


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--installation', type=Path, required=True, help='map-free Places.app or flat payload exported with --with-editor')
    parser.add_argument('--project', type=Path, required=True, help='tiny revision-one project directory')
    parser.add_argument('--package', type=Path, required=True, help='compiled tiny package with built-in chair dependency')
    parser.add_argument('--out', type=Path, required=True, help='evidence directory; cases/ must not exist')
    options = parser.parse_args()
    verify(*(path.resolve() for path in (options.installation, options.project, options.package, options.out)))
