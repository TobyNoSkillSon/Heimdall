"""scripts/bundle_models.py: staged models are clones that later source changes never reach, and the Drama engine's
freshness follows content, not mtimes (BLD-22: a checkout that only touched mtimes stopped the personal bundle)."""
import json, os, sys, tempfile, time, unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bundle_models as b  # noqa: E402


def write(path, text, age=0):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    when = time.time() - age
    os.utime(path, (when, when))


class SwiftNotices(unittest.TestCase):
    def test_notice_and_receipt_must_both_match_the_pin(self):
        def pins(v):
            return {'pins': [{'identity': 'mlx-swift', 'state': {'version': v}}]}

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            runtime = root / 'worker'
            write(root / 'crates/archive/embedding/native/Package.resolved', json.dumps(pins('1.2.3')))
            write(runtime / 'source.json', json.dumps({'packages': pins('1.2.3')}))
            notice = root / 'THIRD_PARTY_NOTICES.md'
            write(notice, '**mlx-swift 1.2.3**')
            b.check_swift_notices(root, runtime)
            for stale in ['', 'mlx-swift 1.2.3 and mlx-swift 1.2.2']:
                write(notice, stale)
                with self.assertRaisesRegex(RuntimeError, 'mlx-swift mismatch'):
                    b.check_swift_notices(root, runtime)
            write(notice, 'mlx-swift 1.2.3')
            write(runtime / 'source.json', json.dumps({'packages': pins('1.2.2')}))
            with self.assertRaisesRegex(RuntimeError, 'mlx-swift mismatch'):
                b.check_swift_notices(root, runtime)


class Place(unittest.TestCase):
    def test_a_staged_copy_keeps_its_bytes_when_the_source_changes(self):
        root = Path(tempfile.mkdtemp())
        write(root / "src.bin", "weights v1")
        b.place(root / "src.bin", root / "staged.bin")
        write(root / "src.bin", "weights v2")
        self.assertEqual((root / "staged.bin").read_text(), "weights v1")

    def test_an_existing_target_is_replaced(self):
        root = Path(tempfile.mkdtemp())
        write(root / "src.bin", "new")
        write(root / "staged.bin", "old")
        b.place(root / "src.bin", root / "staged.bin")
        self.assertEqual((root / "staged.bin").read_text(), "new")


class T3EnginePath(unittest.TestCase):
    """t3native (integration 20 Nov): Heimdall T3's bundled Drama 3 engine reads its own weights path."""
    def test_the_staged_engine_names_heimdall_t3s_path_and_the_source_keeps_the_personal_one(self):
        root = Path(tempfile.mkdtemp())
        write(root / "src/engine/model-path.txt", "~/.cache/heimdall/drama\n")
        (root / "staged/engine").mkdir(parents=True)
        b.place(root / "src/engine/model-path.txt", root / "staged/engine/model-path.txt")
        b.point_engine_at(root / "staged", "~/.cache/heimdall-t3/drama\n")
        self.assertEqual((root / "staged/engine/model-path.txt").read_text(), "~/.cache/heimdall-t3/drama\n")
        self.assertEqual((root / "src/engine/model-path.txt").read_text(), "~/.cache/heimdall/drama\n")

    def test_the_t3_path_file_names_the_same_weights_elsewhere(self):
        engine = b.ROOT / "crates/speak/drama3/engine"
        personal = (engine / "model-path.txt").read_text().strip()
        own = (b.ROOT / "crates/app/t3native/drama3-model-path.txt").read_text().strip()
        self.assertNotEqual(own, personal)
        self.assertEqual(own.rsplit("/", 1)[1], personal.rsplit("/", 1)[1])

    def test_no_heimdall_t3_file_lives_in_the_shared_drama3_folder(self):
        # Integration review 21 Nov (F14): the personal voice gate compares every engine file with the qualified lab,
        # the personal bundle copies the engine folder, and its prepare fingerprint covers all of crates/speak/drama3.
        shared = b.ROOT / "crates/speak/drama3"
        self.assertEqual([p for p in shared.rglob("*") if "t3native" in p.name or "t3" == p.stem], [])


class EngineFreshness(unittest.TestCase):
    def setUp(self):
        self.engine = Path(tempfile.mkdtemp())
        for name in ["Cargo.toml", "Cargo.lock", "src/main.rs", "vendor/mlx/lib.c"]:
            write(self.engine / name, f"source {name}", age=100)
        write(self.engine / "vendor/mlx/target/build.o", "build output", age=0)   # never a source
        self.binary = self.engine / "target/release/heimdall-drama3-engine"
        write(self.binary, "engine built from the sources", age=50)

    def current(self):
        return b.engine_is_current(self.binary, self.engine)

    def test_a_binary_newer_than_its_sources_is_current(self):
        self.assertTrue(self.current())

    def test_a_checkout_that_only_touches_mtimes_keeps_it_current(self):
        self.assertTrue(self.current())   # stamped while it passes the mtime rule
        for name in ["Cargo.toml", "src/main.rs"]:
            os.utime(self.engine / name)   # git rewrote them with the same bytes
        self.assertTrue(self.current())

    def test_a_changed_source_makes_it_stale(self):
        self.assertTrue(self.current())
        write(self.engine / "src/main.rs", "source changed")
        self.assertFalse(self.current())

    def test_an_older_binary_without_a_stamp_is_stale(self):
        os.utime(self.engine / "src/main.rs")
        self.assertFalse(self.current())

    def test_a_rebuild_is_current_and_a_later_revert_is_not(self):
        self.assertTrue(self.current())
        write(self.engine / "src/main.rs", "source changed", age=10)
        write(self.binary, "engine built from the changed sources", age=5)
        self.assertTrue(self.current())   # rebuilt: newer than its sources, stamped again
        write(self.engine / "src/main.rs", "source src/main.rs")   # back to the first sources, binary not rebuilt
        self.assertFalse(self.current())


class DefaultDecider(unittest.TestCase):
    """Personal T3 uses bundled V10, otherwise V9 with V8 rollback.
    Public builds require cleared V11 assets and cannot select old downloads."""
    V9 = "d1/mmbert-heimdall-v9"
    FOLDER = "d1/d1-2B-heimdall-v8-4bit"
    ROLLBACK = "d1/d1-2B-heimdall-v7-4bit"
    FILES = ["calibration.json", "config.json", "model.safetensors", "tokenizer.json", "tokenizer_config.json"]

    def test_personal_v10_or_v9_and_public_v11_only(self):
        source = (b.ROOT / "crates/decide/src/precision.rs").read_text()
        self.assertIn("pub const DEFAULT: DeciderModel = DeciderModel::V9;", source)
        self.assertIn("pub const DEFAULT: Precision = Precision::Int4;", source)
        self.assertIn(f'"{self.V9}"', source)
        self.assertIn('"d1/d1-2B-heimdall-v8-4bit"', source)
        settings = (b.ROOT / "crates/app/src/settings.rs").read_text()
        self.assertIn("if v10_bundled() {return decide::precision::DeciderModel::V10;}", settings)
        self.assertIn("crate::edition::PUBLIC.then_some(decide::precision::DeciderModel::V13)", settings)
        self.assertNotIn("crate::edition::PUBLIC.then_some(if p == Precision::Int4 { DeciderModel::V8 }", settings)

    def test_the_personal_bundle_ships_the_v9_folder(self):
        lock = json.loads((b.ROOT / "crates/decide/scripts/models.lock.json").read_text())
        rows = [r for r in lock["files"] if r["path"].startswith(self.V9 + "/")]
        self.assertEqual(sorted(Path(r["path"]).name for r in rows), self.FILES)
        self.assertTrue(all(r.get("bundle", True) for r in rows), "every file of the default decider ships")

    def test_v8_ships_in_4_bit_only_and_v7_4_bit_stays_as_the_rollback(self):
        lock = json.loads((b.ROOT / "crates/decide/scripts/models.lock.json").read_text())
        paths = [r["path"] for r in lock["files"] if r.get("bundle", True)]
        self.assertFalse([p for p in paths if p.startswith(("d1/d1-2B-heimdall-v8/", "d1/d1-2B-heimdall-v8-8bit/"))])
        self.assertEqual(sorted(Path(p).name for p in paths if p.startswith(self.ROLLBACK + "/")), self.FILES)

    def test_the_personal_bundle_ships_the_default_folder(self):
        lock = json.loads((b.ROOT / "crates/decide/scripts/models.lock.json").read_text())
        rows = [r for r in lock["files"] if r["path"].startswith(self.FOLDER + "/")]
        self.assertEqual(sorted(Path(r["path"]).name for r in rows), self.FILES)
        self.assertTrue(all(r.get("bundle", True) for r in rows), "every file of the default decider ships")

    def test_bundle_models_ships_only_v13_decider(self):
        src = (b.ROOT / "scripts/bundle_models.py").read_text()
        self.assertIn("runtime-v13.lock.json", src)
        self.assertNotIn("runtime-v10.lock.json", src)
        self.assertNotIn("runtime-v5.lock.json", src)
        self.assertNotIn("crates/decide/scripts/models.lock.json", src)

    def test_no_unreleased_or_legacy_decider_in_public_downloads(self):
        lock = json.loads((b.ROOT / "crates/app/src/model_downloads.lock.json").read_text())
        deciders = [g for g in lock["groups"] if g["id"].startswith("decider-")]
        self.assertEqual([g["id"] for g in deciders], ["decider-v13"])
        self.assertEqual(len(deciders[0]["files"]), 7)
        for group in lock["groups"]:
            for row in group["files"]:
                self.assertNotIn("heimdall-d1-", row["url"])

    def test_the_local_v8_4_bit_folder_matches_the_lock(self):
        """The personal build bundles models/decide/d1/d1-2B-heimdall-v8-4bit; skipped where models/ is absent (a
        worktree, CI). Sizes only: hashing 1.35 GB belongs to bundle_models.py's own check."""
        models = b.ROOT / "models" / "decide"
        if not (models / self.FOLDER).is_dir():
            self.skipTest(f"{models / self.FOLDER} is not here")
        lock = json.loads((b.ROOT / "crates/decide/scripts/models.lock.json").read_text())
        for r in (r for r in lock["files"] if r["path"].startswith(self.FOLDER + "/")):
            self.assertEqual((models / r["path"]).stat().st_size, r["bytes"], r["path"])


if __name__ == "__main__":
    unittest.main()
