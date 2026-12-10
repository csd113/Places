"""macOS distribution gates: runtime linkage, destination safety and rollback.

The runtime preflight rejects unexpected dependencies without a native launch.
The package.sh fixture protects the shared export parent, refuses protected or
redirected destinations, and preserves both previous products when publication
fails. The real export remains opt-in after a native release build.
"""
from __future__ import annotations

import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location('bundle_macos', ROOT / 'release/bundle-macos.py')
BUNDLE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BUNDLE)
PACKAGE_SH = ROOT / "release" / "package.sh"
RELEASE_BINARY = ROOT / "target" / "release" / "places"


def check_destination(destination: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["sh", str(PACKAGE_SH), "--check-destination", str(destination)],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
        timeout=60,
    )


class MacRuntimePreflightTests(unittest.TestCase):
    def test_minimum_os_is_read_from_linked_payload_not_assumed_from_rust(self):
        # Prevent advertising Rust's older deployment target when the bundled
        # SDL requires a newer OS. Canned load commands cost no native launch.
        with patch.object(BUNDLE, 'run', return_value='    minos 11.0\n    minos 27.0\n'):
            self.assertEqual(BUNDLE.minimum_macos(Path('SDL3')), '27.0')
        with patch.object(BUNDLE, 'run', return_value='no build version'):
            with self.assertRaisesRegex(ValueError, 'cannot determine minimum'):
                BUNDLE.minimum_macos(Path('SDL3'))

    def test_spaces_preserved_and_extra_dependencies_refused(self):
        with tempfile.TemporaryDirectory(prefix='places runtime ') as temporary:
            root = Path(temporary)
            sdl = root / 'libSDL3.0.dylib'
            sdl.write_bytes(b'fixture')
            player = root / 'places'
            apple = '/usr/lib/libSystem.B.dylib'

            def otool(*args):
                path = args[-1]
                names = [str(sdl), apple]
                return f'{path}:\n' + ''.join(f'\t{name} (compatibility version 1.0.0, current version 1.0.0)\n' for name in names)

            with patch.object(BUNDLE, 'run', side_effect=otool):
                source, links = BUNDLE.inspect([player])
                self.assertEqual(source, sdl.resolve())
                self.assertEqual(links[player], str(sdl))
            with patch.object(BUNDLE, 'dependencies', return_value=[str(sdl), '/opt/other/libbad.dylib']):
                with self.assertRaisesRegex(ValueError, 'expected only SDL3'):
                    BUNDLE.inspect([player])
            with patch.object(BUNDLE, 'dependencies', side_effect=[[str(sdl)], [str(sdl), '/opt/other/libbad.dylib']]):
                with self.assertRaisesRegex(ValueError, 'SDL3 has unsupported'):
                    BUNDLE.inspect([player])


@unittest.skipIf(os.name == "nt", "POSIX package.sh fixture; Windows uses package-windows.py")
class PackageDestinationGuardTests(unittest.TestCase):
    def directory_symlink(self, target, link):
        try:
            os.symlink(target, link, target_is_directory=True)
        except OSError as error:
            if getattr(error, 'winerror', None) == 1314:
                self.skipTest('Windows directory-symlink privilege is unavailable; no host policy is changed')
            raise

    def test_map_free_export_validates_menu_without_baking_gameplay_maps(self):
        # A tiny fake release player protects script dependency boundaries on
        # every CI run, without Rust compilation, SDL or a production-map bake.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / 'source'
            (source / 'release').mkdir(parents=True)
            shutil.copyfile(PACKAGE_SH, source / 'release/package.sh')
            shutil.copyfile(ROOT / 'release/export_maps.py', source / 'release/export_maps.py')
            (source / 'release/desktop-assets.json').write_text(
                '{"format":1,"exclude":{},"elevator":[],"external_atlases":{},"identical_sheets":[]}')
            # Script-only payload fixture: native dependency relocation is
            # checked separately with mocked otool and by explicit macOS QA.
            (source / 'release/bundle-macos.py').write_text('import sys\nassert len(sys.argv) == 3\n')
            (source / 'docs').mkdir()
            (source / 'docs/INSTALLATION.md').write_text('installation fixture')
            (source / 'docs/EDITOR.md').write_text('editor fixture')
            (source / 'Cargo.toml').write_text('[package]\nversion = "0.9.0"\n')
            (source / 'README.md').write_text('[Installation](docs/INSTALLATION.md)\n')
            (source / 'THIRD_PARTY_LICENSES.txt').write_text('fixture')
            (source / 'LICENSE').write_text('project license fixture')
            for name in ('shared', 'environments', 'entities', 'diagnostic', 'levels', 'audio', 'editor'):
                (source / 'assets' / name).mkdir(parents=True)
            # Pool's nested environment resources must retain their
            # byte custody in this tiny fixture instead of baking the collection.
            janitor = source / 'assets/environments/janitor_closet/models/fixture.glb'
            janitor.parent.mkdir(parents=True)
            janitor.write_bytes(b'janitor runtime fixture')
            runtime_metadata = {
                'catalog.json': b'{"assets": []}\n',
                'gameplay.json': b'{"physics": {"fixture:crate": {"mass": 2}}}\n',
            }
            for name, data in runtime_metadata.items():
                (source / 'assets' / name).write_bytes(data)
            # Protect newly required sound payload/credit custody in the existing
            # tiny export fixture; no device, decoder or map bake is involved.
            audio_payload = {'catalog.json': b'{"format_version":1,"cues":[]}\n',
                             'fixture.wav': b'RIFF fixture bytes', 'credits.txt': b'CC0 source credit'}
            for name, data in audio_payload.items():
                (source / 'assets/audio' / name).write_bytes(data)
            # Host Finder state is not a runtime asset. This tiny fixture also
            # protects platform payload parity without another packaging run.
            (source / 'assets/audio/.DS_Store').write_bytes(b'host Finder metadata')
            (source / 'assets/editor/fixture.png').write_bytes(b'editor preview fixture')
            (source / 'assets/completed-models.json').write_text('{"authoring": "only"}')
            (source / 'assets/shared/branding').mkdir()
            (source / 'assets/shared/branding/places.png').write_bytes(b'source artwork')
            (source / 'assets/environments/source.blend').write_bytes(b'unique model authoring source')
            (source / 'assets/environments/CABINET_ARTWORK_PROMPTS.md').write_text('source prompts')
            # Even an existing optional package is excluded unless requested.
            (source / 'assets/levels/unselected.placesmap').write_bytes(b'not a map')
            player = source / 'target/release/places'
            player.parent.mkdir(parents=True)
            player.write_text('#!/bin/sh\nexit 0\n')
            player.chmod(0o755)
            # LSR-01: script-level admission/rollback gate, not a fake claim of
            # native package validity. The real compiler is exercised explicitly.
            menu = source / 'assets/shared/menu/scene.bin'
            menu.parent.mkdir(parents=True)
            menu.write_bytes(b'menu fixture')
            compiler = source / 'target/release/places-map-compiler'
            compiler.write_text('#!/bin/sh\nprintf \'%s\\n\' \'{"dependencies_intact":true}\'\n')
            compiler.chmod(0o755)
            output = root / 'export'
            output.mkdir()
            (output / 'keep.txt').write_text('unique sibling')
            result = subprocess.run(['sh', str(source / 'release/package.sh'), str(output)],
                                    text=True, capture_output=True, timeout=30, check=False)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual((output / 'keep.txt').read_text(), 'unique sibling')
            self.assertFalse((source / 'levels').exists())
            self.assertFalse((output / 'Places/places-map-compiler').exists(), 'validator need not be exported')
            for payload in (output / 'Places', output / 'Places.app/Contents/Resources'):
                # Protect project-license custody in the existing tiny export
                # fixture, with no additional bake or native-process cost.
                self.assertEqual((payload / 'LICENSE').read_text(), 'project license fixture')
                for name, data in runtime_metadata.items():
                    self.assertEqual((payload / 'assets' / name).read_bytes(), data)
                for name, data in audio_payload.items():
                    self.assertEqual((payload / 'assets/audio' / name).read_bytes(), data)
                self.assertEqual(list(payload.rglob('.DS_Store')), [])
                self.assertEqual((payload / 'assets/environments/janitor_closet/models/fixture.glb').read_bytes(),
                                 janitor.read_bytes())
                self.assertFalse((payload / 'assets/completed-models.json').exists())
                self.assertFalse((payload / 'assets/shared/branding').exists())
                self.assertFalse((payload / 'assets/environments/source.blend').exists())
                self.assertFalse((payload / 'assets/environments/CABINET_ARTWORK_PROMPTS.md').exists())
                self.assertFalse((payload / 'levels').exists(), 'writable levels belong in user storage')
                self.assertEqual((payload / 'docs/INSTALLATION.md').read_text(), 'installation fixture')
                self.assertEqual((payload / 'README.md').read_text(), '[Installation](docs/INSTALLATION.md)\n')
                self.assertEqual(list(payload.rglob('*.placesmap')), [])
            compiler = source / 'target/release/places-map-compiler'
            previous_menu = (output / 'Places/assets/shared/menu/scene.bin').read_bytes()
            # The optional host export is only copied into the stage. A stale
            # selection must still fail the verify gate before either layout is published.
            prepared = root / 'prepared menu.placesmap'
            prepared.write_bytes(b'host menu fixture')
            for failure in ('dependencies', 'stale'):
                with self.subTest(failure=failure):
                    compiler.write_text('#!/bin/sh\n'
                                        'case "$1" in\n'
                                        'validate) case "$2" in */.places-package-stage.*/Places/assets/shared/menu/scene.bin) ;; *) exit 8;; esac;;\n'
                                        'verify) [ "$9" = --require-current ] || exit 8;;\n'
                                        '*) exit 8;;\n'
                                        'esac\n'
                                        + ('printf \'%s\\n\' \'{"dependencies_intact":false}\'\n' if failure == 'dependencies' else
                                           'if [ "$1" = verify ]; then echo "fixture stale" >&2; exit 9; fi\n'
                                           'printf \'%s\\n\' \'{"dependencies_intact":true}\'\n'), newline='\n')
                    rejected = subprocess.run(['sh', str(source / 'release/package.sh'),
                                               '--menu-package', str(prepared), str(output)],
                                              text=True, capture_output=True, timeout=30, check=False)
                    self.assertNotEqual(rejected.returncode, 0)
                    self.assertIn('Bundled menu dependencies are not intact' if failure == 'dependencies' else 'fixture stale',
                                  rejected.stderr)
            for payload in (output / 'Places', output / 'Places.app/Contents/Resources'):
                self.assertEqual((payload / 'assets/shared/menu/scene.bin').read_bytes(), previous_menu)
            self.assertEqual((output / 'keep.txt').read_text(), 'unique sibling')
            compiler.write_text('#!/bin/sh\nprintf \'%s\\n\' \'{"dependencies_intact":true}\'\n')
            compiler.chmod(0o755)
            with_compiler = subprocess.run(['sh', str(source / 'release/package.sh'), '--with-compiler', str(output)],
                                           text=True, capture_output=True, timeout=30, check=False)
            self.assertEqual(with_compiler.returncode, 0, with_compiler.stdout + with_compiler.stderr)
            for binary in (output / 'Places/places-map-compiler', output / 'Places.app/Contents/MacOS/places-map-compiler'):
                self.assertEqual(binary.read_bytes(), compiler.read_bytes())
            editor = source / 'target/release/places-editor'
            editor.write_text('#!/bin/sh\nexit 0\n')
            editor.chmod(0o755)
            with_editor = subprocess.run(['sh', str(source / 'release/package.sh'), '--with-editor',
                                          '--menu-package', str(prepared), str(output)],
                                         text=True, capture_output=True, timeout=30, check=False)
            self.assertEqual(with_editor.returncode, 0, with_editor.stdout + with_editor.stderr)
            self.assertEqual(menu.read_bytes(), previous_menu)
            for binary in (output / 'Places/places-editor', output / 'Places.app/Contents/MacOS/places-editor'):
                self.assertEqual(binary.read_bytes(), editor.read_bytes())
            for payload in (output / 'Places', output / 'Places.app/Contents/Resources'):
                self.assertEqual((payload / 'docs/EDITOR.md').read_text(), 'editor fixture')
                self.assertEqual((payload / 'assets/editor/fixture.png').read_bytes(), b'editor preview fixture')
                self.assertEqual((payload / 'assets/shared/menu/scene.bin').read_bytes(), prepared.read_bytes())
            # Force the second publication rename to fail. Both previous
            # products must survive, not just unrelated export-root siblings.
            for product in ('Places', 'Places.app'):
                (output / product / 'previous.txt').write_text(product)
            commands = root / 'commands'
            commands.mkdir()
            move = commands / 'mv'
            # A shell fixture has no interpreter-path/shebang ambiguity on Git
            # for Windows, and still injects the same second-rename failure.
            move.write_text('#!/bin/sh\n'
                            'parent=${1%/*}; case "${parent##*/}/${1##*/}" in .places-package-stage.*/Places.app) exit 7;; esac\n'
                            'exec /bin/mv "$@"\n', encoding='utf-8', newline='\n')
            move.chmod(0o755)
            # Resolve the injected PATH entry inside the shell. A Windows
            # drive colon is not a POSIX PATH separator, even under Git sh.
            failed = subprocess.run(['sh', '-c',
                                     'PATH="$(cd "$1" && pwd -P):$PATH"; export PATH; shift; exec sh "$@"',
                                     'package-rollback-probe', str(commands),
                                     str(source / 'release/package.sh'), '--with-editor', str(output)],
                                    text=True, capture_output=True, timeout=30, check=False)
            self.assertNotEqual(failed.returncode, 0)
            for product in ('Places', 'Places.app'):
                self.assertEqual((output / product / 'previous.txt').read_text(), product)
            self.assertEqual((output / 'keep.txt').read_text(), 'unique sibling')
            self.assertEqual(list(output.glob('.places-package-stage.*')), [])

    def test_dangerous_destinations_are_refused(self):
        cases = {
            "filesystem root": Path("/"),
            "home directory": Path.home(),
            "repository root": ROOT,
            "repository ancestor": ROOT.parent,
        }
        for label, destination in cases.items():
            with self.subTest(label=label):
                result = check_destination(destination)
                self.assertNotEqual(
                    result.returncode, 0, f"{label} must be refused: {result.stdout}"
                )
                self.assertIn("refusing", result.stdout.lower())

    def test_the_guard_creates_nothing(self):
        with tempfile.TemporaryDirectory() as directory:
            absent = Path(directory) / "new-export"
            result = check_destination(absent)
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertFalse(absent.exists(), "the check must not create the root")

    def test_symlinked_product_is_refused_without_touching_its_target(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "export"
            outside = Path(directory) / "outside"
            root.mkdir()
            outside.mkdir()
            target = outside / "keep-me.txt"
            target.write_text("unrelated")
            self.directory_symlink(outside, root / "Places")
            result = check_destination(root)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("symlink", result.stdout.lower())
            self.assertTrue(target.is_file(), "the symlink target must be untouched")

    def test_symlinked_root_cannot_disguise_a_protected_destination(self):
        # A logical `cd`/`pwd` would keep the link path, letting a symlinked
        # root bypass the home/repository refusal. The guard resolves the real
        # target, including through an intermediate link.
        with tempfile.TemporaryDirectory() as directory:
            home_link = Path(directory) / "home-link"
            self.directory_symlink(Path.home(), home_link)
            repo_link = Path(directory) / "repo-link"
            self.directory_symlink(ROOT, repo_link)
            chained = Path(directory) / "chained-link"
            self.directory_symlink(home_link, chained)
            for label, destination in {
                "home symlink": home_link,
                "repository symlink": repo_link,
                "chained home symlink": chained,
            }.items():
                with self.subTest(label=label):
                    result = check_destination(destination)
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn("refusing", result.stdout.lower())

    def test_unrelated_siblings_survive_a_real_packaging_run(self):
        if os.environ.get("PLACES_TEST_EXPORT") != "1":
            self.skipTest("explicit native export acceptance: set PLACES_TEST_EXPORT=1 after building; "
                          "set PLACES_TEST_MENU when the checkout menu predates the host compiler")
        if not RELEASE_BINARY.is_file():
            self.skipTest(
                "no release binary at target/release/places; "
                "run `cargo build --release` first"
            )
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "export"
            root.mkdir()
            sentinel = root / "keep-me.txt"
            sentinel.write_text("unrelated data")
            unrelated_dir = root / "photos"
            unrelated_dir.mkdir()
            (unrelated_dir / "holiday.txt").write_text("also unrelated")

            command = ["sh", str(PACKAGE_SH)]
            menu_package = os.environ.get("PLACES_TEST_MENU")
            if menu_package:
                command.extend(["--menu-package", menu_package])
            command.append(str(root))
            result = subprocess.run(
                command,
                cwd=ROOT,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                check=False,
                timeout=900,
            )
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertTrue(sentinel.is_file(), "the sentinel file must survive")
            self.assertEqual(sentinel.read_text(), "unrelated data")
            self.assertTrue((unrelated_dir / "holiday.txt").is_file())
            self.assertTrue((root / "Places" / "places").is_file())
            self.assertFalse((root / "Places" / "levels").exists())
            self.assertTrue(
                (root / "Places.app" / "Contents" / "MacOS" / "places").is_file()
            )
            self.assertTrue(
                (
                    root
                    / "Places.app"
                    / "Contents"
                    / "Resources"
                    / "assets"
                    / "catalog.json"
                ).is_file()
            )


if __name__ == "__main__":
    unittest.main()
