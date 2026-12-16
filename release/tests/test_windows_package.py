"""Windows packaging destination guards, independent of the host."""
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

RELEASE = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('package_windows', RELEASE / 'package-windows.py')
PACKAGER = importlib.util.module_from_spec(SPEC)
with patch.object(sys, 'path', [str(RELEASE), *sys.path]):
    SPEC.loader.exec_module(PACKAGER)


class WindowsDestinationTests(unittest.TestCase):
    def test_protected_existing_and_redirected_destinations_are_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary).resolve(strict=True)
            fresh = root / 'fresh export'
            self.assertEqual(PACKAGER.destination(fresh), fresh.resolve())
            self.assertFalse(fresh.exists(), 'the guard must not create the destination')

            (fresh / 'Places').mkdir(parents=True)
            with self.assertRaisesRegex(ValueError, 'Places already exists'):
                PACKAGER.destination(fresh)

            for protected in (PACKAGER.ROOT, PACKAGER.ROOT.parent, Path.home()):
                with self.subTest(protected=protected):
                    with self.assertRaisesRegex(ValueError, 'Refusing source, home or ancestor'):
                        PACKAGER.destination(protected)

            outside = root / 'outside'
            outside.mkdir()
            link = root / 'redirected'
            try:
                os.symlink(outside, link, target_is_directory=True)
            except OSError as error:
                if getattr(error, 'winerror', None) == 1314:
                    self.skipTest('Windows directory-symlink privilege is unavailable; no host policy is changed')
                raise
            with self.assertRaisesRegex(ValueError, 'redirected destination'):
                PACKAGER.destination(link / 'payload')
            self.assertFalse((outside / 'payload').exists())


if __name__ == '__main__':
    unittest.main()
