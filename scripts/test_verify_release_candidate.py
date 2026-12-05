"""Fast checks of verify_release_candidate.py's bundle-content rules (no signing, no candidate needed)."""
import importlib.util
import plistlib
import tempfile
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location('verify_release_candidate', Path(__file__).with_name('verify_release_candidate.py'))
verify = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(verify)
MACHO = b'\xcf\xfa\xed\xfe' + b'\0' * 60

def bundle_with_islands(root, identifier=verify.ISLANDS_HELPER_ID, cli=True, helper=True):
    bundle = Path(root)/'Heimdall.app'
    (bundle/'Contents/MacOS').mkdir(parents=True)
    if cli:
        (bundle/verify.ISLANDS_CLI).write_bytes(MACHO)
    app = bundle/verify.ISLANDS_HELPER
    (app/'Contents/MacOS').mkdir(parents=True)
    if helper:
        (app/'Contents/MacOS/FloatingIslands').write_bytes(MACHO)
    (app/'Contents/Info.plist').write_bytes(plistlib.dumps({'CFBundleIdentifier': identifier, 'CFBundleExecutable': 'FloatingIslands', 'LSUIElement': True}))
    return bundle

class Signer(unittest.TestCase):
    CERT = ' and anchor apple generic and certificate leaf[subject.CN] = "Apple Development: x (ABC)"'
    def test_the_personal_candidate_beside_the_renamed_t3_edition_needs_the_same_certificate(self):
        personal = 'designated => identifier "dev.heimdall.app"' + self.CERT
        t3 = 'designated => identifier "dev.heimdall.t3app"' + self.CERT
        other = 'designated => identifier "dev.heimdall.t3app" and anchor apple generic and certificate leaf[subject.CN] = "Someone else"'
        self.assertTrue(verify.same_signer(personal, personal, 'dev.heimdall.app'))
        self.assertTrue(verify.same_signer(personal, t3, 'dev.heimdall.t3app'))
        self.assertFalse(verify.same_signer(personal, other, 'dev.heimdall.t3app'))
        self.assertFalse(verify.same_signer(personal, t3, 'dev.heimdall.app'), 'a personal install must match exactly')

class IslandsContent(unittest.TestCase):
    def test_the_helper_and_cli_are_checked_with_their_own_identifiers(self):
        with tempfile.TemporaryDirectory() as d:
            bundle = bundle_with_islands(d)
            self.assertEqual(verify.islands_code(bundle), [(bundle/'Contents/MacOS/islands', 'dev.heimdall.app'),
                                                           (bundle/'Contents/Helpers/FloatingIslands.app', 'dev.heimdall.floatingislands')])

    def test_a_missing_cli_or_helper_or_a_wrong_identifier_fails(self):
        for kwargs, message in [({'cli': False}, 'islands CLI'), ({'helper': False}, 'helper missing'), ({'identifier': 'dev.vault.floatingislands'}, 'identifier')]:
            with tempfile.TemporaryDirectory() as d, self.subTest(kwargs):
                with self.assertRaisesRegex(AssertionError, message):
                    verify.islands_code(bundle_with_islands(d, **kwargs))

    def test_the_bundle_script_builds_the_helper_and_signs_it_before_the_outer_bundle(self):
        script = (Path(__file__).with_name('bundle.sh')).read_text()
        call = script.index('scripts/bundle_islands.sh "$BUNDLE" "$IDENTITY"')
        self.assertLess(call, script.index('codesign --force --sign "$IDENTITY" --identifier "$BUNDLE_ID" "$BUNDLE"\n'))
        # bundle.sh's one cargo call builds both islands binaries (no lab feature) and hands them over in ISLANDS_BIN;
        # bundle_islands.sh builds them itself only when run alone.
        self.assertIn('SHIPPED+=(-p islands --bin FloatingIslands --bin islands); export ISLANDS_BIN=', script)
        helper = (Path(__file__).with_name('bundle_islands.sh')).read_text()
        self.assertIn('if [[ -n "${ISLANDS_BIN:-}" ]]; then BIN="$ISLANDS_BIN"', helper)
        self.assertIn('cargo build --release -p islands --bins ${CARGO_BUILD_JOBS:+-j', helper)
        self.assertNotIn('--features lab', helper + script)
        self.assertIn('Contents/Helpers/FloatingIslands.app', helper)
        self.assertIn(verify.ISLANDS_HELPER_ID, helper)

class WorkscreenContent(unittest.TestCase):
    """The work screen (14 Nov): its helper ships in Contents/Helpers, signed as the app, before the outer bundle."""
    def test_the_helper_is_checked_and_a_missing_one_fails(self):
        with tempfile.TemporaryDirectory() as d:
            bundle = Path(d)/'Heimdall.app'
            (bundle/'Contents/Helpers').mkdir(parents=True)
            with self.assertRaisesRegex(AssertionError, 'work-screen helper'):
                verify.workscreen_code(bundle)
            for rel in verify.WORKSCREEN_HELPERS[:2]:
                (bundle/rel).write_bytes(MACHO)
            with self.assertRaisesRegex(AssertionError, 'heimdall-workscreen-watch'):
                verify.workscreen_code(bundle)   # the watcher is required too
            (bundle/verify.WORKSCREEN_HELPERS[2]).write_bytes(MACHO)
            self.assertEqual([p.name for p, _ in verify.workscreen_code(bundle)],
                             ['heimdall-workscreen', 'heimdall-workscreen-displays', 'heimdall-workscreen-watch'])

    def test_the_bundle_script_signs_it_before_the_outer_bundle(self):
        script = (Path(__file__).with_name('bundle.sh')).read_text()
        call = script.index('scripts/bundle_workscreen.sh "$BUNDLE" "$IDENTITY" "$BUNDLE_ID"')
        self.assertLess(call, script.index('codesign --force --sign "$IDENTITY" --identifier "$BUNDLE_ID" "$BUNDLE"\n'))

if __name__ == '__main__':
    unittest.main()
