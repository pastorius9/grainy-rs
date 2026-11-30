"""Offline regression checks for publication gates."""
from contextlib import redirect_stderr, redirect_stdout
import io
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

import layout
import make_macos
import make_public
import notices
import publish_release
import scan_public


class PublicationTests(unittest.TestCase):
    def test_windows_signing_status_belongs_to_the_downloaded_zip(self):
        digest = 'a' * 64
        for signed in (False, True):
            state = 'signed' if signed else 'unsigned'
            self.assertEqual(publish_release.windows_signed(f'{state}:{digest}', f'sha256:{digest}'), signed)
        for status in ('', 'true', 'signed:' + 'b' * 64, 'unsigned:' + 'b' * 64):
            with self.assertRaises(ValueError):
                publish_release.windows_signed(status, f'sha256:{digest}')

    def test_review_inputs_are_removed(self):
        for name in ('NEON_REVIEW.md', 'REVIEW2.md', 'nested/worker_BRIEF.md', 'CODEX_FINAL.md'):
            self.assertTrue(any(make_public.matches(name, rule) for rule in make_public.REMOVE))

    def test_missing_names_and_flagged_licences_stop_publication(self):
        with TemporaryDirectory() as root:
            self.assertEqual(scan_public.main([root, '--names', str(Path(root) / 'absent')]), 2)
        with self.assertRaises(SystemExit):
            notices.require_reviewed([('generated crate', 'unknown')])

    def test_only_the_documented_font_package_exception_is_accepted(self):
        expression = '(MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0'
        notices.require_reviewed([('epaint_default_fonts 0.37.0', expression)])
        for item in [('epaint_default_fonts 0.37.1', expression),
                     ('epaint_default_fonts 0.37.0', 'no licence file found in the crate package')]:
            with self.assertRaises(SystemExit):
                notices.require_reviewed([item])

    def test_release_artifacts_require_success(self):
        workflow = (make_public.REPO / '.github/workflows/build.yml').read_text(encoding='utf-8')
        self.assertNotIn('!cancelled()', workflow)
        self.assertIn('Clippy (Apple Silicon)', workflow)

    def test_signpath_steps_are_guarded_and_pinned(self):
        workflow = (make_public.REPO / '.github/workflows/build.yml').read_text(encoding='utf-8')
        self.assertIn(
            'signpath/github-action-submit-signing-request@a2c5b60d9c75f073142b653c354b632eedce097b',
            workflow,
        )
        self.assertIn("vars.SIGNPATH_ORGANIZATION_ID != ''", workflow)
        self.assertNotIn('GrainyRS-${{ steps.version.outputs.version }}-windows-x64-unsigned', workflow)

    def test_release_notes_append_signing_policy_once(self):
        signed = publish_release.append_signing_policy('## Grainy RS 0.6.0\n\nFixes.', 'pastorius9/grainy-rs', signed=True)
        self.assertIn('### Code signing policy', signed)
        self.assertIn(
            'Free code signing provided by [SignPath.io](https://about.signpath.io), '
            'certificate by [SignPath Foundation](https://signpath.org)',
            signed,
        )
        self.assertNotIn('not signed', signed.lower())
        self.assertIn('https://github.com/pastorius9/grainy-rs/blob/main/CODE_SIGNING_POLICY.md', signed)
        self.assertEqual(publish_release.append_signing_policy(signed, 'pastorius9/grainy-rs', signed=True), signed)

        unsigned = publish_release.append_signing_policy(
            '## Grainy RS 0.6.0\n\nFixes.', 'pastorius9/grainy-rs', signed=False
        )
        self.assertIn('### Code signing policy', unsigned)
        self.assertIn(
            'Free code signing provided by [SignPath.io](https://about.signpath.io), '
            'certificate by [SignPath Foundation](https://signpath.org)',
            unsigned,
        )
        self.assertIn('**Status:** The Windows executables are unsigned.', unsigned)
        self.assertIn('https://github.com/pastorius9/grainy-rs/blob/main/CODE_SIGNING_POLICY.md', unsigned)
        self.assertEqual(
            publish_release.append_signing_policy(unsigned, 'pastorius9/grainy-rs', signed=False), unsigned
        )

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            note = root / '0.6.0.md'
            note.write_text('## Grainy RS 0.6.0\n\nNotes.\n', encoding='utf-8')
            (root / 'u').mkdir()
            (root / 's').mkdir()
            args_unsigned = publish_release.release_notes_args(note, 'pastorius9/grainy-rs', False, root / 'u')
            self.assertEqual(args_unsigned[0], '--notes-file')
            self.assertIn('**Status:** The Windows executables are unsigned.', Path(args_unsigned[1]).read_text(encoding='utf-8'))

            args_signed = publish_release.release_notes_args(note, 'pastorius9/grainy-rs', True, root / 's')
            self.assertEqual(args_signed[0], '--notes-file')
            signed_text = Path(args_signed[1]).read_text(encoding='utf-8')
            self.assertIn('SignPath Foundation', signed_text)
            self.assertNotIn('not signed', signed_text.lower())

            missing = root / 'missing.md'
            gen_unsigned = publish_release.release_notes_args(missing, 'pastorius9/grainy-rs', False, root / 'g')
            self.assertEqual(gen_unsigned[:2], ['--generate-notes', '--notes'])
            self.assertIn('**Status:** The Windows executables are unsigned.', gen_unsigned[2])
            self.assertIn('CODE_SIGNING_POLICY.md', gen_unsigned[2])

    def test_release_footer_tracks_artifacts_on_reruns(self):
        repo = 'pastorius9/grainy-rs'
        notes = 'See CODE_SIGNING_POLICY.md for details.'
        for state in (True, False, True):
            notes = publish_release.append_signing_policy(notes, repo, signed=state)
            self.assertIn('Windows executables are ' + ('signed' if state else 'unsigned'), notes)
            self.assertIn('macOS', notes)
            self.assertIn('not notarized', notes)
            self.assertEqual(notes.count('### Code signing policy'), 1)
            notes += '\n## Other notes\n\nKeep this paragraph.\n'
        self.assertIn('See CODE_SIGNING_POLICY.md for details.', notes)
        self.assertEqual(notes.count('Keep this paragraph.'), 3)

    def test_binary_path_check_handles_foreign_slashes_case_and_utf16(self):
        with TemporaryDirectory() as tmp:
            binary = Path(tmp) / 'program'
            root = Path('C:/private/generated project')
            for text in ('C:/Private/Generated Project', r'C:\Private\Generated Project'):
                for encoding in ('utf-8', 'utf-16le'):
                    binary.write_bytes(text.encode(encoding))
                    with self.assertRaises(SystemExit):
                        layout.check_binary_paths(binary, [root])
            binary.write_bytes(b'/build/grainy/src/app.rs')
            layout.check_binary_paths(binary, [root])
        flags = layout.release_env(True)['CARGO_ENCODED_RUSTFLAGS'].split('\x1f')
        self.assertIn('target-feature=+crt-static', flags)
        self.assertIn(f'--remap-path-prefix={layout.REPO}=/build/grainy', flags)

    def test_macos_readme_matches_codesign_identity(self):
        from unittest.mock import patch
        for identity in ('', '-', 'release certificate'):
            with patch.dict('os.environ', GRAINY_SIGN_IDENTITY=identity):
                readme = make_macos.readme_text('1.0.0')
                self.assertIn('not notarized', readme)
                self.assertIn('ad hoc' if identity in ('', '-') else 'self-signed', readme)
                self.assertEqual('Updates keep the same signature' in readme, identity == 'release certificate')

    def test_hdiutil_retries_only_resource_busy_with_growing_delay(self):
        with TemporaryDirectory() as tmp:
            stage = Path(tmp) / 'stage'
            stage.mkdir()
            image = Path(tmp) / 'out.dmg'

            # Succeeds after two transient Resource busy failures.
            outcomes = iter([
                subprocess.CompletedProcess([], 1, stdout='', stderr='hdiutil: create failed - Resource busy\n'),
                subprocess.CompletedProcess([], 1, stdout='', stderr='hdiutil: create failed - Resource busy\n'),
                subprocess.CompletedProcess([], 0, stdout='created: out.dmg\n', stderr=''),
            ])
            sleeps = []
            calls = []

            def fake_runner(cmd, **_kwargs):
                calls.append(cmd)
                image.write_bytes(b'partial')
                return next(outcomes)

            buf = io.StringIO()
            with redirect_stdout(buf):
                make_macos.hdiutil_create(
                    'Grainy RS', stage, image, runner=fake_runner, sleep=sleeps.append, attempts=5, base_delay=2.0
                )
            self.assertEqual(len(calls), 3)
            self.assertEqual(sleeps, [2.0, 4.0])
            output = buf.getvalue()
            self.assertIn('attempt 1/5', output)
            self.assertIn('attempt 2/5', output)
            self.assertIn('retrying in 2s', output)
            self.assertIn('retrying in 4s', output)

            # Non-busy failure fails immediately without retrying.
            sleeps.clear()
            calls.clear()

            def non_busy_runner(cmd, **_kwargs):
                calls.append(cmd)
                return subprocess.CompletedProcess([], 1, stdout='', stderr='hdiutil: create failed - No space left\n')

            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                with self.assertRaises(subprocess.CalledProcessError):
                    make_macos.hdiutil_create(
                        'Grainy RS', stage, image, runner=non_busy_runner, sleep=sleeps.append, attempts=5
                    )
            self.assertEqual(len(calls), 1)
            self.assertEqual(sleeps, [])

            # Persistent Resource busy retries and still fails at the end.
            sleeps.clear()
            calls.clear()

            def always_busy_runner(cmd, **_kwargs):
                calls.append(cmd)
                return subprocess.CompletedProcess([], 1, stdout='', stderr='hdiutil: create failed - Resource busy\n')

            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                with self.assertRaises(subprocess.CalledProcessError):
                    make_macos.hdiutil_create(
                        'Grainy RS',
                        stage,
                        image,
                        runner=always_busy_runner,
                        sleep=sleeps.append,
                        attempts=4,
                        base_delay=1.5,
                    )
            self.assertEqual(len(calls), 4)
            self.assertEqual(sleeps, [1.5, 3.0, 6.0])
