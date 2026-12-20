"""Release publication gates: metadata, artifacts, uploads and archives.

Protect the publication boundary: reject mismatched/corrupt build artifacts,
reject moved tags/published releases, and refuse clobbering existing assets.
These are otherwise untested upload decisions; fixtures total a few bytes and
run in milliseconds. ZIP fixtures protect executable modes and the fixed Windows
launch path across release versions.
"""
import importlib.util
import json
import os
import sys
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location('hosted', ROOT / 'release/hosted.py')
hosted = importlib.util.module_from_spec(SPEC)
with patch.object(sys, 'path', [str(Path(SPEC.origin).parent), *sys.path]):
    SPEC.loader.exec_module(hosted)


class PublishingTests(unittest.TestCase):
    def test_version_metadata_uses_utf8_on_legacy_windows_locales(self):
        # Reproduce the hosted Windows cp1252 changelog failure without a build
        # or Windows dependency: missing encodings use that legacy default.
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / 'release').mkdir()
            (root / 'Cargo.toml').write_text('[package]\nversion="1.2.3"\n', encoding='utf8')
            (root / 'Cargo.lock').write_text('[[package]]\nname="places"\nversion="1.2.3"\n', encoding='utf8')
            (root / 'CHANGELOG.md').write_bytes('## 1.2.3 — Unreleased\r\n'.encode('utf8'))
            (root / 'release/release-projects.json').write_text('{"version":"1.2.3"}', encoding='utf8')

            def legacy_read(path, encoding=None):
                return path.read_bytes().decode(encoding or 'cp1252').replace('\r\n', '\n')

            with patch.object(hosted, 'ROOT', root), patch.object(Path, 'read_text', legacy_read):
                self.assertEqual(hosted.version(), '1.2.3')

    def test_artifacts_must_belong_to_same_run_and_source(self):
        info = dict(version='1.2.3', source_commit='a' * 40, repository='owner/repo', run_id='123')
        with tempfile.TemporaryDirectory() as scratch:
            folder = Path(scratch)
            for product, (platform, _, _, layout) in hosted.PRODUCTS.items():
                path = folder / f'Places-1.2.3-{product}.zip'
                path.write_bytes(b'fixture')
                hosted.write_json(folder / f'{product}.json', dict(
                    **info, platform=platform, layout=layout, archive=path.name, bytes=7, sha256=hosted.digest(path)))
            self.assertEqual(len(hosted.verify_artifacts(folder, info)), 2)
            receipt = folder / 'Windows-x64.json'
            original = json.loads(receipt.read_text())
            for key in ('source_commit', 'run_id', 'version', 'archive'):
                with self.subTest(key=key):
                    hosted.write_json(receipt, original | {key: 'wrong'})
                    with self.assertRaises(ValueError):
                        hosted.verify_artifacts(folder, info)
            hosted.write_json(receipt, original)
            (folder / original['archive']).write_bytes(b'corrupt')
            with self.assertRaises(ValueError):
                hosted.verify_artifacts(folder, info)

    def test_upload_refuses_conflicts_but_resumes_identical_assets(self):
        wanted = [dict(name='app.zip', sha256='a' * 64, bytes=7)]
        self.assertEqual(hosted.upload_plan(wanted, [dict(name='guide.pdf')]), ['app.zip'])
        existing = dict(name='app.zip', digest='sha256:' + 'a' * 64, size=7, state='uploaded')
        self.assertEqual(hosted.upload_plan(wanted, [existing]), [])
        for change in ({'digest': None}, {'digest': 'sha256:wrong'}, {'size': 9}, {'state': 'starter'}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                hosted.upload_plan(wanted, [existing | change])

    def test_destination_requires_exact_tag_commit_and_mutable_draft(self):
        info = dict(version='1.2.3', source_commit='a' * 40, repository='owner/repo')
        draft = dict(id=12, tag_name='v1.2.3', draft=True, immutable=False)
        with patch.dict(os.environ, GITHUB_REF='refs/tags/v1.2.3'):
            # A draft beyond page one must be found without the published-only
            # by-tag endpoint. This models the API visibility boundary cheaply.
            older = [dict(tag_name=f'v0.0.{index}') for index in range(100)]
            with patch.object(hosted, 'api', side_effect=[{'sha': 'a' * 40}, older, [draft]]) as api:
                self.assertEqual(hosted.destination(info), draft)
                self.assertEqual(api.call_args_list[-1].args[0],
                                 'repos/owner/repo/releases?per_page=100&page=2')
            for commit, releases in [('b' * 40, [draft]), ('a' * 40, [draft | {'draft': False}]),
                                     ('a' * 40, [draft | {'immutable': True}]),
                                     ('a' * 40, []), ('a' * 40, [draft, draft])]:
                with patch.object(hosted, 'api', side_effect=[{'sha': commit}, releases]), self.assertRaises(ValueError):
                    hosted.destination(info)
        with patch.dict(os.environ, GITHUB_REF='refs/heads/main'), patch.object(hosted, 'api') as api:
            with self.assertRaises(ValueError):
                hosted.destination(info)
            api.assert_not_called()

    @unittest.skipIf(os.name == 'nt', 'POSIX executable mode fixture')
    def test_archive_preserves_executable_mode_and_contents(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            stage = root / 'stage/Places'
            stage.mkdir(parents=True)
            binary = stage / 'places'
            binary.write_bytes(b'fixture')
            binary.chmod(0o755)
            archive = root / 'payload.zip'
            hosted.archive_payload(stage.parent, archive, platform='macOS-arm64')
            with zipfile.ZipFile(archive) as result:
                self.assertEqual(result.read('Places/places'), b'fixture')
                self.assertEqual((result.getinfo('Places/places').external_attr >> 16) & 0o777, 0o755)

    def test_windows_archives_keep_same_launch_path_across_versions(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            stage = root / 'stage'
            payload = stage / 'Places'
            payload.mkdir(parents=True)
            for version in ('1.2.3', '1.2.4'):
                contents = version.encode('ascii')
                (payload / 'places.exe').write_bytes(contents)
                archive = root / f'Places-{version}-Windows.zip'
                hosted.archive_payload(stage, archive, platform='Windows')
                with zipfile.ZipFile(archive) as result:
                    self.assertEqual(result.read('Places/places.exe'), contents)

            payload.rename(stage / 'Places-1.2.5')
            archive = root / 'Places-1.2.5-Windows.zip'
            with self.assertRaisesRegex(ValueError, 'Places/places[.]exe'):
                hosted.archive_payload(stage, archive, platform='Windows')
            self.assertFalse(archive.exists())


if __name__ == '__main__':
    unittest.main()
