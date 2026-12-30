"""Map release archives and package comparison.

Tiny two-project/three-member ZIPs and mocked native validation keep the release
regressions below one second. Ordinary source tests never build shipped maps.
Package views use the bounded Rust reader for method 93 while comparison checks
both member bytes and the records read after the final archive lookup.
"""
from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
from unittest import mock
from unittest.mock import patch
import zipfile

from release import compare_packages as COMPARE
from release.compare_packages import BLOCK_BYTES, compare, compare_record
from release.package_zip import PackageZip

ROOT = Path(__file__).resolve().parents[2]


def load_release_module(name: str, relative: str):
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


release = load_release_module('release_levels', 'release/package-levels.py')
EXPORT = load_release_module('export_maps', 'release/export_maps.py')
MAPS = load_release_module('regression_maps', 'release/regression_maps.py')


class ReleaseLevelsTests(unittest.TestCase):
    def fixture(self, root, *, missing_collision=False, wrong_version=False, wrong_weather=False, wrong_source=False,
                wrong_sky=False, wrong_ground=False):
        (root / 'release').mkdir()
        maps = root / 'maps'
        maps.mkdir()
        assets = root / 'assets'
        assets.mkdir()
        (assets / 'catalog.json').write_text('{}')
        editor = root / 'editor'
        editor.write_bytes(b'editor identity')
        rows = []
        for project_id, identities in [('collection', ['first', 'second']), ('story', ['chapter'])]:
            project = root / 'projects' / project_id
            project.mkdir(parents=True)
            maintained = dict(id=project_id, levels=[dict(id=identity, source=identity + '.json') for identity in identities])
            if project_id == 'story':
                maintained['package_version'] = '2.0.0'
            (project / 'places.project.json').write_text(json.dumps(maintained))
            name = project_id + '.placesmap'
            packaged = dict(maintained)
            packaged.setdefault('package_version', '1.0.0')
            if wrong_version:
                packaged['package_version'] = '3.0.0'
            index = dict(project=packaged, levels=[], sources={})
            with zipfile.ZipFile(maps / name, 'w') as archive:
                for identity in identities:
                    relative = identity + '.json'
                    authored = {'id': identity}
                    if identity == 'first':
                        authored['sky'] = {'texture': 'outdoor:tex_sky_stars_01'}
                        authored['rooms'] = [{'material': 'core:asphalt'}]
                    if identity == 'second':
                        authored['weather'] = {'kind': 'snow', 'opacity': .1}
                        authored['weather_cycle'] = {'enabled': False, 'max_strength': .45}
                    bytes_ = json.dumps(authored).encode('utf-8')
                    (project / relative).write_bytes(bytes_)
                    recorded = json.dumps({'changed': identity}).encode('utf-8') if wrong_source else bytes_
                    blob = 'blobs/' + hashlib.sha256(recorded).hexdigest() + '.record'
                    archive.writestr(blob, recorded)
                    index['sources'][relative] = blob
                    semantics = json.loads(bytes_)
                    if identity == 'first' and wrong_sky:
                        semantics['sky']['texture'] = 'beach:tex_sky_day_01'
                    if identity == 'first' and wrong_ground:
                        semantics['rooms'][0]['material'] = 'winter:ice_01'
                    if identity == 'second' and wrong_weather:
                        semantics['weather']['opacity'] = .2
                    if identity == 'second':
                        semantics['weather']['count'] = 1400  # compiler-resolved default
                    semantics_name = identity + '.semantics.json'
                    archive.writestr(semantics_name, json.dumps(semantics))
                    manifest_name = identity + '.manifest.json'
                    world = {role: f'{identity}.{role}' for role in ('mesh', 'props', 'collision', 'navigation')}
                    manifest = dict(package_format=3, id=identity, package_id=project_id,
                                    package_version=packaged['package_version'], compiler_fingerprint='fixture',
                                    world=world, dependencies=[],
                                    required_capabilities=['geometry', 'props', 'collision', 'navigation'],
                                    entries=[dict(name=name, role=role) for role, name in world.items()])
                    archive.writestr(manifest_name, json.dumps(manifest))
                    records = {'manifest.json': manifest_name, 'semantics.json': semantics_name}
                    for role, record in world.items():
                        if role != 'collision' or not missing_collision:
                            records[record] = record
                            archive.writestr(record, role.encode())
                    index['levels'].append(dict(id=identity, records=records))
                archive.writestr('project.json', json.dumps(index))
            rows.append(dict(source='projects/' + project_id, package=name))
        (root / 'release/release-projects.json').write_text(json.dumps(dict(version='fixture', projects=rows, excluded=['annex'])))
        return maps, editor, assets

    def test_separate_zip_retains_every_collection_member_and_exact_package_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            maps, editor, assets = self.fixture(root)
            with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                    return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')) as native, \
                    patch.object(release.subprocess, 'check_output', return_value='source-sha\n'):
                output = root / 'levels.zip'
                result = release.package_levels(maps, output, editor, assets)
            self.assertEqual(result['member_count'], 3)
            self.assertEqual(sum(len(member['world']) for package in result['packages'].values()
                                 for member in package['members'].values()), 12)
            with zipfile.ZipFile(output) as archive:
                self.assertEqual(set(archive.namelist()), {'Maps/collection.placesmap', 'Maps/story.placesmap', 'LEVELS.json', 'README.txt'})
                for package in maps.iterdir():
                    self.assertEqual(archive.read('Maps/' + package.name), package.read_bytes())
            verified = [call.args[0] for call in native.call_args_list if call.args[0][1:3] == ['compile', 'verify-project']]
            self.assertEqual([Path(command[3]).name for command in verified], ['collection', 'story'])
            self.assertTrue(all('--require-current' in command and '--level' not in command for command in verified))

    def test_existing_archive_cannot_change_climate_ground_or_recoverable_source(self):
        # The compiler verifies the package's internal consistency. Ensure
        # decoded weather and editable recovery also match the maintained source.
        # Witness each mismatch using the same two projects.
        for patch_values, reason in [({'wrong_weather': True}, 'packaged weather differs'),
                                     ({'wrong_sky': True}, 'packaged sky texture differs'),
                                     ({'wrong_ground': True}, 'packaged rooms ground materials differ'),
                                     ({'wrong_source': True}, 'recoverable source differs')]:
            with self.subTest(reason=reason), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                maps, editor, assets = self.fixture(root, **patch_values)
                with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                        return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')):
                    with self.assertRaisesRegex(ValueError, reason):
                        release.collect(maps, editor, assets)
                self.assertFalse(list(root.glob('*.zip')))

    def test_different_project_release_is_refused_before_output(self):
        # One tiny mocked package guards against normalizing away an explicit
        # release mismatch without requiring a native process.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            maps, editor, assets = self.fixture(root, wrong_version=True)
            with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                    return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')):
                with self.assertRaisesRegex(ValueError, 'packaged project differs'):
                    release.package_levels(maps, root / 'levels.zip', editor, assets)
            self.assertFalse((root / 'levels.zip').exists())

    def test_extra_missing_or_incomplete_content_and_existing_output_preserve_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            maps, editor, assets = self.fixture(root, missing_collision=True)
            sentinel = root / 'keep.zip'
            sentinel.write_bytes(b'unique previous output')
            with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                    return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')):
                with self.assertRaisesRegex(ValueError, 'already exists'):
                    release.package_levels(maps, sentinel, editor, assets)
                extra = maps / 'annex.placesmap'
                extra.write_bytes(b'unselected source stays')
                with self.assertRaisesRegex(ValueError, 'differs from release inventory'):
                    release.package_levels(maps, root / 'extra.zip', editor, assets)
                self.assertEqual(extra.read_bytes(), b'unselected source stays')
                extra.unlink()
                with self.assertRaisesRegex(ValueError, 'intact prepared world'):
                    release.package_levels(maps, root / 'incomplete.zip', editor, assets)
                (maps / 'story.placesmap').unlink()
                with self.assertRaisesRegex(ValueError, 'differs from release inventory'):
                    release.package_levels(maps, root / 'missing.zip', editor, assets)
            self.assertEqual(sentinel.read_bytes(), b'unique previous output')
            self.assertEqual({p.name for p in root.glob('*.zip')}, {'keep.zip'})


class ExternalMapExportTests(unittest.TestCase):
    def test_runtime_export_checks_project_members_instead_of_package_count(self):
        # Tiny ZIP metadata catches a member/package count mismatch and
        # missing or substituted discoveries without native resources.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, payload = root / 'maps', root / 'payload'
            source.mkdir()
            (payload / 'assets/levels').mkdir(parents=True)
            package = source / 'collection.placesmap'
            with zipfile.ZipFile(package, 'w') as archive:
                archive.writestr('project.json', json.dumps({'project': {'id': 'collection'},
                                                            'levels': [{'id': 'first'}, {'id': 'second'}]}))
            for identities in (('first', 'second'), ('first',), ('first', 'first')):
                results = [subprocess.CompletedProcess([], 0, json.dumps({'dependencies_intact': True})),
                           subprocess.CompletedProcess([], 0, ''.join(f'{identity}\tbundled\tpackage\n'
                                                                     for identity in identities), '')]
                with mock.patch.object(EXPORT.subprocess, 'run', side_effect=results), \
                     contextlib.redirect_stdout(io.StringIO()):
                    if identities == ('first', 'second'):
                        EXPORT.export_maps(source, payload, root / 'editor')
                        self.assertEqual((payload / 'assets/levels' / package.name).read_bytes(), package.read_bytes())
                    else:
                        with self.assertRaisesRegex(ValueError, 'differ from selected members'):
                            EXPORT.export_maps(source, payload, root / 'editor')


class PackageZipTests(unittest.TestCase):
    def fixture(self, root):
        path = root / "input.zip"
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("blobs/data", b"small exact fixture")
        data = bytearray(path.read_bytes())
        central = data.index(b"PK\x01\x02")
        for offset in (8, central + 10):
            struct.pack_into("<H", data, offset, 93)
        path.write_bytes(data)
        reader = root / "reader"
        reader.write_bytes(b"mock executable; never invoked")
        return path, reader

    def test_legacy_stays_local_and_method93_uses_one_bounded_copy(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            legacy = root / "legacy.zip"
            with PackageZip(legacy, "w") as archive:
                archive.writestr("manifest.json", b"{}")
            with mock.patch("subprocess.run", side_effect=AssertionError("legacy needs no reader")):
                with PackageZip(legacy) as archive:
                    self.assertEqual(archive.read("manifest.json"), b"{}")
            path, reader = self.fixture(root)
            outputs = []

            def decode(command, **kwargs):
                output = Path(command[5]);outputs.append(output)
                self.assertEqual(command, [str(reader), "compile", "--debug", "repack",
                                          str(path.resolve()), str(output), "1"])
                with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as archive:
                    archive.writestr("blobs/data", b"small exact fixture")
                return subprocess.CompletedProcess(command, 0, "{}", "")

            # Reproduce the same unchanged file reporting different change
            # times through path stat and handle stat on Windows.
            real_stat = Path.stat

            def path_stat(item, *args, **kwargs):
                result = real_stat(item, *args, **kwargs)
                if item == path:
                    fields = ("st_dev", "st_ino", "st_mode", "st_size", "st_mtime_ns")
                    return mock.Mock(st_ctime_ns=result.st_ctime_ns - 1_000_000,
                                     **{name: getattr(result, name) for name in fields})
                return result

            with (mock.patch.object(Path, "stat", path_stat),
                  mock.patch("subprocess.run", side_effect=decode) as decoder):
                with PackageZip(path, editor=reader) as archive:
                    self.assertEqual(archive.read("blobs/data"), b"small exact fixture")
                    with archive.open(archive.getinfo("blobs/data")) as stream:
                        self.assertEqual(stream.read(), b"small exact fixture")
                    self.assertEqual(archive.getinfo("blobs/data").compress_type, 93)
                    self.assertEqual(decoder.call_count, 1)
                    self.assertTrue(outputs[0].is_file())
                self.assertFalse(outputs[0].parent.exists(), "owned compatibility copy is removed at close")

    def test_decoder_errors_and_changed_receipts_remove_owned_copy(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary);path, reader = self.fixture(root)
            for changed in (False, True):
                outputs = []

                def fail(command, **kwargs):
                    output = Path(command[5]);outputs.append(output)
                    if changed:
                        with zipfile.ZipFile(output, "w") as archive:
                            archive.writestr("blobs/data", b"substituted")
                    else:
                        output.write_bytes(b"partial")
                    return subprocess.CompletedProcess(command, 0 if changed else 1, "", "window bound refused")

                with mock.patch("subprocess.run", side_effect=fail):
                    with PackageZip(path, editor=reader) as archive:
                        with self.assertRaises(zipfile.BadZipFile):
                            archive.read("blobs/data")
                    self.assertFalse(outputs[0].parent.exists(), "failure cannot retain a task-owned temp")

    def test_alternate_zip_encoding_and_late_record_mismatch(self):
        payload = b"x" * (BLOCK_BYTES + 7)
        manifest = json.dumps(dict(entries=[dict(name="record", role="fixture")]))
        with tempfile.TemporaryDirectory() as temporary:
            left = Path(temporary) / "stored.zip"
            right = Path(temporary) / "deflated.zip"

            def write(path, mode, record):
                with zipfile.ZipFile(path, "w", compression=mode) as archive:
                    archive.writestr("manifest.json", manifest)
                    archive.writestr("record", record)

            write(left, zipfile.ZIP_STORED, payload)
            write(right, zipfile.ZIP_DEFLATED, payload)
            report = compare(left, right)
            self.assertFalse(report["archive_byte_equal"])
            self.assertTrue(report["quality_equal"])
            self.assertEqual(report["roles"]["fixture"], dict(bytes=len(payload), records=1, equal=1))

            changed = payload[:-1] + b"y"
            write(right, zipfile.ZIP_DEFLATED, changed)
            report = compare(left, right)
            self.assertFalse(report["quality_equal"])
            self.assertEqual(report["differing_records"], [dict(
                name="record", role="fixture", before_sha256=hashlib.sha256(payload).hexdigest(),
                after_sha256=hashlib.sha256(changed).hexdigest())])

    def test_comparison_rejects_identity_change_after_legacy_reads(self):
        with tempfile.TemporaryDirectory() as temporary:
            paths = [Path(temporary) / name for name in ("before.zip", "after.zip")]
            for path in paths:
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr(zipfile.ZipInfo("manifest.json"), '{"entries": []}')

            report = compare(*paths)
            self.assertTrue(report["archive_byte_equal"])
            self.assertTrue(report["quality_equal"])

            real_fstat = os.fstat
            for side in (0, 1):
                with self.subTest(archive=paths[side].name):
                    changed_fd = None

                    def read_record(left, right, name):
                        nonlocal changed_fd
                        record = compare_record(left, right, name)
                        changed_fd = (left, right)[side].fp.fileno()
                        return record

                    def fstat(fd):
                        stat = real_fstat(fd)
                        if fd == changed_fd:
                            return mock.Mock(wraps=stat, st_size=stat.st_size + 1)
                        return stat

                    with (mock.patch("release.compare_packages.compare_record", side_effect=read_record),
                          mock.patch.object(os, "fstat", side_effect=fstat)):
                        with self.assertRaisesRegex(zipfile.BadZipFile, "package changed since opening"):
                            compare(*paths)


class PackageComparisonQualityTests(unittest.TestCase):
    def test_package_comparison_rejects_any_mesh_or_metadata_difference(self):
        with tempfile.TemporaryDirectory() as directory:
            def package(name, stage="v1", title="Room", mesh=b"exact mesh bytes"):
                path = Path(directory) / name
                manifest = dict(name=title, compiler_fingerprint=stage,
                                entries=[dict(name="blobs/world.mesh", role="mesh")])
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr("manifest.json", json.dumps(manifest))
                    archive.writestr("blobs/world.mesh", mesh)
                return path
            original = package("before.zip")
            same = package("same.zip")
            self.assertTrue(COMPARE.compare(original, same)["quality_equal"])
            stage_edit = package("stage.zip", stage="v2")
            self.assertFalse(COMPARE.compare(original, stage_edit)["quality_equal"])
            self.assertTrue(COMPARE.compare(original, stage_edit, True)["quality_equal"])
            self.assertFalse(COMPARE.compare(original, package("title.zip", title="Other"), True)["quality_equal"])
            self.assertFalse(COMPARE.compare(original, package("mesh.zip", mesh=b"wrong mesh bytes"), True)["quality_equal"])

    def test_input_key_exception_verifies_only_new_texture_identities(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            image = root / "normal.png"
            image.write_bytes(b"existing input bytes; never decoded by the comparator")
            dependency = dict(kind="texture", path=image.name, bytes=image.stat().st_size,
                              sha256=hashlib.sha256(image.read_bytes()).hexdigest())
            def package(filename, dependencies, **changes):
                path = root / filename
                value = dict(compiler_fingerprint="v1",
                             dependencies=dependencies, entries=[], name="Test")
                value.update(changes)
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr("manifest.json", json.dumps(value))
                return path
            original = package("old.zip", [])
            updated = package("new.zip", [dependency], compiler_fingerprint="v2")
            self.assertFalse(COMPARE.compare(original, updated, True)["quality_equal"])
            self.assertTrue(COMPARE.compare(original, updated, asset_root=root)["quality_equal"])
            self.assertFalse(COMPARE.compare(original, package("name.zip", [dependency], name="Changed"), asset_root=root)["quality_equal"])
            image.write_bytes(b"corrupt")
            self.assertFalse(COMPARE.compare(original, updated, asset_root=root)["quality_equal"])


class MapRegressionInventoryTests(unittest.TestCase):
    def test_nested_controls_and_coincident_level_ids_are_not_omitted(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ("first", "nested/second"):
                path = root / "tests/fixtures/levels" / (name + ".json")
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(json.dumps(dict(id="same_id", spawn={})))
            rows = MAPS.inventory(root)
            self.assertEqual(len(rows), 2)
            self.assertEqual(len({row["key"] for row in rows}), 2)
            self.assertEqual({row["level"] for row in rows}, {"same_id"})
            project = root / "maps/projects/collection"
            (project / "levels").mkdir(parents=True)
            (root / "maps/levels").mkdir()
            (root / "maps/levels/lineup.txt").write_text("collection\n")
            manifest = dict(schema="places-project", id="collection", entry_level="first",
                            levels=[dict(id=identity, source=f"levels/{identity}.json")
                                    for identity in ("first", "second")])
            (project / "places.project.json").write_text(json.dumps(manifest))
            for identity in ("first", "second"):
                (project / f"levels/{identity}.json").write_text(json.dumps(dict(id=identity)))
            rows = MAPS.inventory(root)
            self.assertEqual(len(rows), 3, 'the complete project is one campaign export')
            bundle, = [row for row in rows if row['classification'] == 'playable-project']
            self.assertEqual(bundle['project_members'], ['first', 'second'])
            self.assertEqual(len(bundle['member_sources']), 2)

    def test_normal_compile_uses_editor_and_preserves_source_siblings(self):
        row = dict(key="fixture__one", source="tests/fixtures/levels/one.json", classification="playable")
        commands = MAPS.planned_commands(row, Path("/editor"), Path("/evidence"))
        self.assertTrue(all(command[:2] == [str(Path("/editor")), "compile"] for command in commands))
        self.assertEqual([command[2] for command in commands], ["build", "verify", "validate"])
        self.assertEqual(commands[0][3], str(ROOT / row["source"]))
        self.assertEqual(Path(commands[0][commands[0].index("--out") + 1]), Path("/evidence/packages/fixture__one.placesmap"))
        self.assertIn("--require-current", commands[1])

    def test_evidence_is_never_overwritten(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "receipt.json"
            MAPS.write_new(path, dict(first=True))
            with self.assertRaises(FileExistsError):
                MAPS.write_new(path, dict(first=False))
            self.assertEqual(json.loads(path.read_text()), dict(first=True))

    def test_installation_is_explicit_and_fixtures_reuse_a_stable_prepared_root(self):
        shipped = dict(key="shipped", source="maps/levels/demo.json", classification="playable")
        fixture = dict(key="fixture", source="tests/fixtures/levels/sample.json", classification="playable")
        editor, out, prepared = Path("/editor"), Path("/evidence"), Path("/stable")
        for row, expected in ((shipped, str(ROOT / "assets/levels/demo.placesmap")),
                              (fixture, "/stable/fixture.placesmap")):
            command = MAPS.planned_commands(row, editor, out, prepared_root=prepared,
                                            install_source_packages=True)[0]
            self.assertEqual(Path(command[command.index("--out") + 1]), Path(expected))
        command = MAPS.planned_commands(shipped, editor, out)[0]
        self.assertEqual(Path(command[command.index("--out") + 1]), Path("/evidence/packages/shipped.placesmap"))
        # Two IDs protect complete-project export and per-member verification;
        # this only plans CLI arguments and never prepares a world.
        project = dict(key="project", source="maps/projects/collection/places.project.json",
                       distribution_id="collection", project_members=["first", "second"],
                       classification="playable-project")
        commands = MAPS.planned_commands(project, editor, out, install_source_packages=True)
        self.assertEqual([command[2] for command in commands],
                         ["export-project", "verify", "verify", "verify-project", "validate"])
        self.assertEqual(commands[0][commands[0].index("--out")+1],
                         str(ROOT / "assets/levels/collection.placesmap"))
        self.assertEqual([command[command.index("--level")+1] for command in commands[1:3]],
                         ["first", "second"])


if __name__ == '__main__':
    unittest.main()
