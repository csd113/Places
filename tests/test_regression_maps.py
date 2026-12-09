"""Inventory scope and command safety; actual results come from the native campaign."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("regression_maps", ROOT / "release/regression_maps.py")
MAPS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MAPS)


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


if __name__ == "__main__":
    unittest.main()
