"""Map release archives, package comparison and benchmark package identity.

Tiny two-project/three-member ZIPs and mocked native validation keep the release
regressions below one second; ordinary source tests never bake shipped maps.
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
from release.curated_maps import lineup, source_levels
from release.package_zip import PackageZip
from tests.built_maps import selected_distributions, selected_sources

ROOT = Path(__file__).resolve().parents[2]


def load_release_module(name: str, relative: str):
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


release = load_release_module('release_levels', 'release/package-levels.py')
EXPORT = load_release_module('export_maps', 'release/export_maps.py')
MAPS = load_release_module('regression_maps', 'release/regression_maps.py')
FRAME = load_release_module('frame_time', 'maps/projects/performance-lab/acceptance/frame_time.py')


class ReleaseLevelsTests(unittest.TestCase):
    def fixture(self, root, *, failed_full=False, wrong_version=False, wrong_weather=False, wrong_source=False,
                wrong_sky=False, wrong_ground=False):
        (root / 'release').mkdir()
        maps = root / 'maps'
        maps.mkdir()
        assets = root / 'assets'
        assets.mkdir()
        (assets / 'catalog.json').write_text('{}')
        compiler = root / 'compiler'
        compiler.write_bytes(b'compiler identity')
        rows = []
        for project_id, identities in [('collection', ['hub', 'home']), ('story', ['chapter'])]:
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
                    if identity == 'hub':
                        authored['sky'] = {'texture': 'outdoor:tex_sky_stars_01'}
                        authored['rooms'] = [{'material': 'core:asphalt'}]
                    if identity == 'home':
                        authored['weather'] = {'kind': 'snow', 'opacity': .1}
                        authored['weather_cycle'] = {'enabled': False, 'max_strength': .45}
                    bytes_ = json.dumps(authored).encode('utf-8')
                    (project / relative).write_bytes(bytes_)
                    recorded = json.dumps({'changed': identity}).encode('utf-8') if wrong_source else bytes_
                    blob = 'blobs/' + hashlib.sha256(recorded).hexdigest() + '.record'
                    archive.writestr(blob, recorded)
                    index['sources'][relative] = blob
                    semantics = json.loads(bytes_)
                    if identity == 'hub' and wrong_sky:
                        semantics['sky']['texture'] = 'beach:tex_sky_day_01'
                    if identity == 'hub' and wrong_ground:
                        semantics['rooms'][0]['material'] = 'winter:ice_01'
                    if identity == 'home' and wrong_weather:
                        semantics['weather']['opacity'] = .2
                    if identity == 'home':
                        semantics['weather']['count'] = 1400  # compiler-resolved default
                    semantics_name = identity + '.semantics.json'
                    archive.writestr(semantics_name, json.dumps(semantics))
                    manifest_name = identity + '.manifest.json'
                    manifest = dict(compiler_fingerprint='fixture', variants=[dict(lightmap_quality='off'),
                        dict(lightmap_quality='full', lightmap_failure='fallback' if failed_full else None,
                             entries=dict(lightmaps='atlas'))])
                    archive.writestr(manifest_name, json.dumps(manifest))
                    index['levels'].append(dict(id=identity, records={
                        'manifest.json': manifest_name, 'semantics.json': semantics_name}))
                archive.writestr('project.json', json.dumps(index))
            rows.append(dict(source='projects/' + project_id, package=name))
        (root / 'release/release-projects.json').write_text(json.dumps(dict(version='fixture', projects=rows, excluded=['annex'])))
        return maps, compiler, assets

    def test_separate_zip_retains_every_collection_member_and_exact_package_bytes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            maps, compiler, assets = self.fixture(root)
            with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                    return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')) as native, \
                    patch.object(release.subprocess, 'check_output', return_value='source-sha\n'):
                output = root / 'levels.zip'
                result = release.package_levels(maps, output, compiler, assets)
            self.assertEqual((result['member_count'], result['variant_count']), (3, 6))
            with zipfile.ZipFile(output) as archive:
                self.assertEqual(set(archive.namelist()), {'Maps/collection.placesmap', 'Maps/story.placesmap', 'LEVELS.json', 'README.txt'})
                for package in maps.iterdir():
                    self.assertEqual(archive.read('Maps/' + package.name), package.read_bytes())
            verified = [call.args[0] for call in native.call_args_list if call.args[0][1] == 'verify-project']
            self.assertEqual([Path(command[2]).name for command in verified], ['collection', 'story'])
            self.assertTrue(all('--require-current' in command and '--level' not in command for command in verified))

    def test_existing_archive_cannot_change_climate_ground_or_recoverable_source(self):
        # The compiler validates the internally consistent bytes, not whether
        # decoded weather or editable recovery still match the maintained source.
        # Witness each mismatch in the existing two-project, no-bake fixture.
        for patch_values, reason in [({'wrong_weather': True}, 'packaged weather differs'),
                                     ({'wrong_source': True}, 'recoverable source differs')]:
            with self.subTest(reason=reason), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                maps, compiler, assets = self.fixture(root, **patch_values)
                with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                        return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')):
                    with self.assertRaisesRegex(ValueError, reason):
                        release.collect(maps, compiler, assets)
                self.assertFalse(list(root.glob('*.zip')))

    def test_different_project_release_is_refused_before_output(self):
        # One tiny mocked package guards against normalizing away an explicit
        # release mismatch; no map bake or native process is added.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            maps, compiler, assets = self.fixture(root, wrong_version=True)
            with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                    return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')):
                with self.assertRaisesRegex(ValueError, 'packaged project differs'):
                    release.package_levels(maps, root / 'levels.zip', compiler, assets)
            self.assertFalse((root / 'levels.zip').exists())

    def test_extra_missing_or_fallback_content_and_existing_output_preserve_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            maps, compiler, assets = self.fixture(root, failed_full=True)
            sentinel = root / 'keep.zip'
            sentinel.write_bytes(b'unique previous output')
            with patch.object(release, 'ROOT', root), patch.object(release.subprocess, 'run',
                    return_value=subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')):
                with self.assertRaisesRegex(ValueError, 'already exists'):
                    release.package_levels(maps, sentinel, compiler, assets)
                extra = maps / 'annex.placesmap'
                extra.write_bytes(b'unselected source stays')
                with self.assertRaisesRegex(ValueError, 'differs from release inventory'):
                    release.package_levels(maps, root / 'extra.zip', compiler, assets)
                self.assertEqual(extra.read_bytes(), b'unselected source stays')
                extra.unlink()
                with self.assertRaisesRegex(ValueError, 'intact Static and Full'):
                    release.package_levels(maps, root / 'fallback.zip', compiler, assets)
                (maps / 'story.placesmap').unlink()
                with self.assertRaisesRegex(ValueError, 'differs from release inventory'):
                    release.package_levels(maps, root / 'missing.zip', compiler, assets)
            self.assertEqual(sentinel.read_bytes(), b'unique previous output')
            self.assertEqual({p.name for p in root.glob('*.zip')}, {'keep.zip'})


class ExternalMapExportTests(unittest.TestCase):
    def test_runtime_export_checks_project_members_instead_of_package_count(self):
        # Tiny ZIP metadata catches the nine-members/one-package mismatch and
        # missing or substituted discoveries without native resources or baking.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, payload = root / 'maps', root / 'payload'
            source.mkdir()
            (payload / 'assets/levels').mkdir(parents=True)
            package = source / 'collection.placesmap'
            with zipfile.ZipFile(package, 'w') as archive:
                archive.writestr('project.json', json.dumps({'project': {'id': 'environments'},
                                                            'levels': [{'id': 'hub'}, {'id': 'home'}]}))
            for identities in (('hub', 'home'), ('hub',), ('hub', 'hub')):
                results = [subprocess.CompletedProcess([], 0, json.dumps({'dependencies_intact': True})),
                           subprocess.CompletedProcess([], 0, ''.join(f'{identity}\tbundled\tpackage\n'
                                                                     for identity in identities), '')]
                with mock.patch.object(EXPORT.subprocess, 'run', side_effect=results), \
                     contextlib.redirect_stdout(io.StringIO()):
                    if identities == ('hub', 'home'):
                        EXPORT.export_maps(source, payload, root / 'compiler')
                        self.assertEqual((payload / 'assets/levels' / package.name).read_bytes(), package.read_bytes())
                    else:
                        with self.assertRaisesRegex(ValueError, 'differ from selected members'):
                            EXPORT.export_maps(source, payload, root / 'compiler')

    def test_archived_exports_refuse_renamed_projects_and_embedded_members_but_keep_beam(self):
        # A few hundred bytes protect against stale export directories and
        # filename-only filtering. Native validation is mocked; no bake or GPU.
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source, payload = root / 'maps', root / 'payload'
            source.mkdir()
            destination = payload / 'assets/levels'
            destination.mkdir(parents=True)
            policy = json.loads((ROOT / 'release/release-projects.json').read_text(encoding='utf-8'))
            for row in policy['archived_projects']:
                for kind in ('filename', 'project', 'member', 'standalone'):
                    with self.subTest(project=row['project_id'], kind=kind):
                        package = source / (row['package'] if kind == 'filename' else 'renamed.placesmap')
                        with zipfile.ZipFile(package, 'w') as archive:
                            if kind == 'standalone':
                                archive.writestr('manifest.json', json.dumps({'id': row['level_ids'][0]}))
                            else:
                                archive.writestr('project.json', json.dumps({
                                    'project': {'id': row['project_id'] if kind == 'project' else 'other'},
                                    'levels': [{'id': row['level_ids'][0] if kind == 'member' else 'other'}]}))
                        original = package.read_bytes()
                        with mock.patch.object(EXPORT.subprocess, 'run', return_value=
                                subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', '')) as native:
                            with self.assertRaisesRegex(ValueError, '[Aa]rchived'):
                                EXPORT.export_maps(source, payload, root / 'compiler')
                            self.assertEqual(native.call_count, 0 if kind == 'filename' else 1)
                        self.assertEqual(package.read_bytes(), original)
                        self.assertEqual(list(destination.iterdir()), [])
                        package.unlink()
            beam = json.loads((ROOT / 'maps/projects/beam/places.project.json').read_text(encoding='utf-8'))
            package = source / 'beam.placesmap'
            with zipfile.ZipFile(package, 'w') as archive:
                archive.writestr('project.json', json.dumps({'project': beam, 'levels': beam['levels']}))
            results = [subprocess.CompletedProcess([], 0, '{"dependencies_intact":true}', ''),
                       subprocess.CompletedProcess([], 0, ''.join(row['id'] + '\tinstalled\n' for row in beam['levels']), '')]
            with mock.patch.object(EXPORT.subprocess, 'run', side_effect=results), \
                    contextlib.redirect_stdout(io.StringIO()):
                EXPORT.export_maps(source, payload, root / 'compiler')
            self.assertEqual((destination / package.name).read_bytes(), package.read_bytes())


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
                output = Path(command[4]);outputs.append(output)
                self.assertEqual(command, [str(reader), "--debug", "repack",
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

            with (mock.patch.dict(os.environ, PLACES_COMPILER=str(reader)),
                  mock.patch.object(Path, "stat", path_stat),
                  mock.patch("subprocess.run", side_effect=decode) as decoder):
                with PackageZip(path) as archive:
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
                    output = Path(command[4]);outputs.append(output)
                    if changed:
                        with zipfile.ZipFile(output, "w") as archive:
                            archive.writestr("blobs/data", b"substituted")
                    else:
                        output.write_bytes(b"partial")
                    return subprocess.CompletedProcess(command, 0 if changed else 1, "", "window bound refused")

                with mock.patch.dict(os.environ, PLACES_COMPILER=str(reader)), mock.patch("subprocess.run", side_effect=fail):
                    with PackageZip(path) as archive:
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
    def test_package_comparison_rejects_any_lighting_or_metadata_difference(self):
        with tempfile.TemporaryDirectory() as directory:
            def package(name, stage="v1", title="Room", lighting=b"exact HDR bytes"):
                path = Path(directory) / name
                manifest = dict(name=title, lighting_fingerprint=stage,
                                entries=[dict(name="blobs/atlas.lightmaps", role="lightmaps")])
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr("manifest.json", json.dumps(manifest))
                    archive.writestr("blobs/atlas.lightmaps", lighting)
                return path
            original = package("before.zip")
            same = package("same.zip")
            self.assertTrue(COMPARE.compare(original, same)["quality_equal"])
            stage_edit = package("stage.zip", stage="v2")
            self.assertFalse(COMPARE.compare(original, stage_edit)["quality_equal"])
            self.assertTrue(COMPARE.compare(original, stage_edit, True)["quality_equal"])
            self.assertFalse(COMPARE.compare(original, package("title.zip", title="Other"), True)["quality_equal"])
            self.assertFalse(COMPARE.compare(original, package("lighting.zip", lighting=b"wrong HDR bytes"), True)["quality_equal"])

    def test_input_key_exception_verifies_only_new_texture_identities(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            image = root / "normal.png"
            image.write_bytes(b"existing input bytes; never decoded by the comparator")
            dependency = dict(kind="texture", path=image.name, bytes=image.stat().st_size,
                              sha256=hashlib.sha256(image.read_bytes()).hexdigest())
            def package(filename, dependencies, **changes):
                path = root / filename
                value = dict(compiler_fingerprint="v1", lighting_fingerprint="stage1",
                             dependencies=dependencies, entries=[], name="Test")
                value.update(changes)
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr("manifest.json", json.dumps(value))
                return path
            original = package("old.zip", [])
            updated = package("new.zip", [dependency], compiler_fingerprint="v2", lighting_fingerprint="stage2")
            self.assertFalse(COMPARE.compare(original, updated, True)["quality_equal"])
            self.assertTrue(COMPARE.compare(original, updated, asset_root=root)["quality_equal"])
            self.assertFalse(COMPARE.compare(original, package("name.zip", [dependency], name="Changed"), asset_root=root)["quality_equal"])
            image.write_bytes(b"corrupt")
            self.assertFalse(COMPARE.compare(original, updated, asset_root=root)["quality_equal"])


class MapRegressionInventoryTests(unittest.TestCase):
    def test_progressive_order_keeps_every_actual_path_and_coincident_id(self):
        rows = MAPS.inventory(ROOT)
        actual = {path.relative_to(ROOT).as_posix() for directory in MAPS.MAP_ROOTS
                  for path in (ROOT / directory).rglob("*.json")}
        actual.update(source.relative_to(ROOT).as_posix() for _, source in MAPS.lineup()
                      if MAPS.project_manifest(source) is not None)
        progressive = [source for source in MAPS.PROGRESSIVE_SOURCES if source in actual]
        self.assertEqual([row["source"] for row in rows[:len(progressive)]], progressive)
        self.assertEqual({row["source"] for row in rows}, actual)
        self.assertEqual(len(rows), len(actual))
        remaining = [row["source"] for row in rows[len(progressive):]]
        self.assertEqual(remaining, sorted(remaining))
        self.assertTrue({"architecture_before", "architecture_after", "material_transport"}.issubset({row["level"] for row in rows}))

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
            project = root / "maps/projects/environments"
            (project / "levels").mkdir(parents=True)
            (root / "maps/levels").mkdir()
            (root / "maps/levels/lineup.txt").write_text("environments\n")
            manifest = dict(schema="places-project", id="environments", entry_level="hub",
                            levels=[dict(id=identity, source=f"levels/{identity}.json")
                                    for identity in ("hub", "pool")])
            (project / "places.project.json").write_text(json.dumps(manifest))
            for identity in ("hub", "pool"):
                (project / f"levels/{identity}.json").write_text(json.dumps(dict(id=identity)))
            rows = MAPS.inventory(root)
            self.assertEqual(len(rows), 3, 'the complete project is one campaign export')
            bundle, = [row for row in rows if row['classification'] == 'playable-project']
            self.assertEqual(bundle['project_members'], ['hub', 'pool'])
            self.assertEqual(len(bundle['member_sources']), 2)

    def test_intended_negative_and_synthetic_cpu_contracts_are_explicit(self):
        rows = MAPS.inventory(ROOT)
        by_source = {row["source"]: row for row in rows}
        invalid = by_source["tests/fixtures/levels/invalid/geometry_invalid.json"]
        boundary = by_source["tests/fixtures/levels/capacity_beyond_former_limits.json"]
        broken = by_source["tests/fixtures/levels/geometry_broken.json"]
        self.assertFalse(MAPS.supported(invalid))
        self.assertFalse(MAPS.supported(boundary))
        self.assertTrue(MAPS.supported(broken))
        self.assertIn("synthetic", boundary["scope_reason"])
        self.assertIn("Loader-valid", broken["scope_reason"])

    def test_normal_compile_does_not_reduce_variants_or_mutate_source_siblings(self):
        row = dict(key="fixture__one", source="tests/fixtures/levels/one.json", classification="playable")
        commands = MAPS.planned_commands(row, Path("/compiler"), Path("/evidence"))
        self.assertEqual([command[1] for command in commands], ["build", "verify", "validate"])
        self.assertNotIn("--variants", commands[0])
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
        compiler, out, prepared = Path("/compiler"), Path("/evidence"), Path("/stable")
        for row, expected in ((shipped, str(ROOT / "assets/levels/demo.placesmap")),
                              (fixture, "/stable/fixture.placesmap")):
            command = MAPS.planned_commands(row, compiler, out, prepared_root=prepared,
                                            install_source_packages=True)[0]
            self.assertEqual(Path(command[command.index("--out") + 1]), Path(expected))
        command = MAPS.planned_commands(shipped, compiler, out)[0]
        self.assertEqual(Path(command[command.index("--out") + 1]), Path("/evidence/packages/shipped.placesmap"))
        # Two IDs protect complete-project export and per-member verification;
        # this only plans CLI arguments and never prepares a world.
        project = dict(key="project", source="maps/projects/environments/places.project.json",
                       distribution_id="environments", project_members=["hub", "pool"],
                       classification="playable-project")
        commands = MAPS.planned_commands(project, compiler, out, install_source_packages=True)
        self.assertEqual([command[1] for command in commands],
                         ["export-project", "verify", "verify", "validate"])
        self.assertEqual(commands[0][commands[0].index("--out")+1],
                         str(ROOT / "assets/levels/environments.placesmap"))
        self.assertEqual([command[command.index("--level")+1] for command in commands[1:3]],
                         ["hub", "pool"])


class CuratedSourceSelectionTests(unittest.TestCase):
    def test_default_acceptance_covers_every_lineup_source(self):
        with mock.patch.dict(os.environ):
            os.environ.pop('PLACES_PACKAGE_TEST_IDS', None)
            expected = [path for _, source in lineup() for _, path in source_levels(source)]
            self.assertEqual(selected_sources(), expected)
            self.assertTrue(expected)

    def test_archive_shards_reject_unknown_or_duplicate_distributions(self):
        identity, source = lineup()[0]
        for selected in ('', 'obsolete_dev_map', f'{identity},{identity}'):
            with mock.patch.dict(os.environ, PLACES_PACKAGE_TEST_IDS=selected):
                with self.assertRaises(ValueError):
                    selected_sources()
        with mock.patch.dict(os.environ, PLACES_PACKAGE_TEST_IDS=identity):
            self.assertEqual(selected_distributions(), [(identity, source)])
            self.assertEqual(selected_sources(), [path for _, path in source_levels(source)])


class FrameTimeIdentityTests(unittest.TestCase):
    # Prevent acceptance of another discovered package/member: two tiny ZIPs and
    # short log strings add unique project/runtime identity coverage, no bake/GPU.
    # A sub-KiB mocked codec boundary protects older Python installations and
    # invalid reader receipts without baking maps, loading a GPU or a codec.
    def test_zstd_metadata_uses_bounded_rust_reader_and_checks_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            package = Path(directory) / "new-format.placesmap"
            with zipfile.ZipFile(package, "w") as archive:
                archive.writestr("manifest.json", b'{"id":"member"}')
            identity = "a" * 64
            with mock.patch.object(zipfile.ZipFile, "read", side_effect=NotImplementedError), \
                 mock.patch.object(FRAME.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, identity + "\n", "")) as invoke:
                self.assertEqual(FRAME.package_manifest_identity(package, "member", Path("bounded-reader")), identity)
                self.assertEqual(invoke.call_args.args[0], ["bounded-reader", "--debug", "manifest-identity", str(package), "member"])
                invoke.return_value.stdout = "wrong member receipt"
                with self.assertRaises(ValueError):
                    FRAME.package_manifest_identity(package, "member", Path("bounded-reader"))
                info = zipfile.ZipInfo("project.json")
                info.compress_type = 93
                invoke.return_value.stdout = identity + "\n"
                with mock.patch.object(zipfile.ZipFile, "infolist", return_value=[info]), \
                     mock.patch.object(zipfile.ZipFile, "read", side_effect=AssertionError("must use bounded Rust")):
                    self.assertEqual(FRAME.package_manifest_identity(package, "member", Path("bounded-reader")), identity)

    def test_project_member_uses_same_identity_as_single_map_manifest(self):
        raw = b'{"id":"member","variants":[]}\n'
        with tempfile.TemporaryDirectory() as directory:
            single = Path(directory) / "single.placesmap"
            project = Path(directory) / "project.placesmap"
            with zipfile.ZipFile(single, "w") as archive:
                archive.writestr("manifest.json", raw)
            with zipfile.ZipFile(project, "w") as archive:
                archive.writestr("project.json", json.dumps(dict(levels=[
                    dict(id="member", records={"manifest.json": "blobs/member.record"})])))
                archive.writestr("blobs/member.record", raw)
            expected = hashlib.sha256(raw).hexdigest()
            self.assertEqual(FRAME.package_manifest_identity(single, "member"), expected)
            self.assertEqual(FRAME.package_manifest_identity(project, "member"), expected)
            for package in (single, project):
                with self.assertRaises(ValueError):
                    FRAME.package_manifest_identity(package, "another")

    def test_runtime_must_load_planned_member_content_and_unscripted_variant(self):
        digest = "a" * 64
        def line(level="member", variant="full", sha=digest):
            return f"[loading] package identity level={level} variant={variant} sha256={sha} source=/map\n"
        FRAME.verify_runtime_identity(line(), "member", "full", digest)
        FRAME.verify_runtime_identity(line() + line(variant="off"), "member", None, digest)
        for log in ("", line(level="another"), line(sha="b" * 64), line(variant="off")):
            with self.assertRaises(RuntimeError):
                FRAME.verify_runtime_identity(log, "member", "full", digest)
        with self.assertRaises(RuntimeError):
            FRAME.verify_runtime_identity(line(sha="b" * 64), "member", None, digest)

    def test_unrecoverable_spawn_cannot_qualify_native_timings(self):
        # The Home wall-overlap recipe rendered nonzero geometry while falling
        # below the map. One warning string protects timing qualification;
        # no executable, assets, bake or wall-clock assertion is needed.
        FRAME.verify_player_recovery("[loading] committed home\n[bench] 15 draws")
        FRAME.verify_player_recovery("[script] Help: escaped map has no clear spawn destination")
        with self.assertRaisesRegex(RuntimeError, "correct the benchmark spawn"):
            FRAME.verify_player_recovery("[bench] 15 draws\n[movement] escaped map has no clear spawn destination; correct the level spawn")


if __name__ == '__main__':
    unittest.main()
