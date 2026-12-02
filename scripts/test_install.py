"""Exercise the public installer and formula with isolated release files."""
import hashlib
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

INSTALLER = Path(__file__).resolve().parents[1] / 'install.sh'
FORMULA = INSTALLER.parent / 'scripts/render_formula.sh'


class InstallTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / 'home'
        self.home.mkdir()
        self.tools = self.root / 'tools'
        self.tools.mkdir()
        self.destination = self.root / 'installed bin'
        self.destination.mkdir()
        self.installed = self.destination / 'everett'
        self.old = b'#!/bin/sh\necho "everett previous"\n'
        self.installed.write_bytes(self.old)
        self.installed.chmod(0o755)
        system = subprocess.check_output(['uname', '-s'], text=True).strip()
        machine = subprocess.check_output(['uname', '-m'], text=True).strip()
        targets = {'Linux-x86_64': 'x86_64-unknown-linux-musl', 'Linux-aarch64': 'aarch64-unknown-linux-musl', 'Linux-arm64': 'aarch64-unknown-linux-musl', 'Darwin-arm64': 'aarch64-apple-darwin', 'Darwin-x86_64': 'x86_64-apple-darwin'}
        self.name = 'everett-' + targets[system + '-' + machine]
        self.package = self.root / self.name
        self.package.mkdir()
        self.archive = self.root / (self.name + '.tar.gz')
        self.script(self.tools / 'curl', '#!/bin/sh\nset -eu\ncp "$INSTALL_TEST_RELEASE/${2##*/}" "$4"\n')

    def script(self, path, text):
        path.write_text(text)
        path.chmod(0o755)

    def release(self, body):
        self.script(self.package / 'everett', '#!/bin/sh\n' + body)
        with tarfile.open(self.archive, 'w:gz') as stream:
            stream.add(self.package, arcname=self.name)
        self.checksum = Path(str(self.archive) + '.sha256')
        self.checksum.write_text(hashlib.sha256(self.archive.read_bytes()).hexdigest() + '  ' + self.archive.name + '\n')

    def install(self, version="v9.0.0", release=None):
        result = subprocess.run(['sh', str(INSTALLER)], env={'HOME': str(self.home), 'PATH': str(self.tools) + ':/usr/bin:/bin', 'EVERETT_VERSION': version, 'EVERETT_INSTALL_DIR': str(self.destination), 'INSTALL_TEST_RELEASE': str(release or self.root)}, capture_output=True, text=True, timeout=15)
        self.assertFalse(list(self.destination.glob('.everett-install.*')), 'staging files leaked')
        return result

    def rejected(self):
        result = self.install()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.installed.read_bytes(), self.old)
        self.assertNotIn('installed ', result.stdout)

    def test_broken_candidate_preserves_installed_binary_and_fails(self):
        self.release('exit 7\n')
        self.rejected()

    def test_empty_or_wrong_version_preserves_installed_binary(self):
        for body in ['exit 0\n', 'echo "not Everett"\n']:
            with self.subTest(body=body):
                self.release(body)
                self.rejected()

    def test_checksum_failure_preserves_installed_binary(self):
        self.release('echo "everett 9.0.0"\n')
        self.checksum.write_text('0' * 64 + '  ' + self.archive.name + '\n')
        self.rejected()

    def test_manifest_cannot_verify_a_different_file(self):
        self.release('echo "everett 9.0.0"\n')
        other = b'I was downloaded as the manifest, not as the archive.'
        # An absolute filename may point at a valid file even when the
        # downloaded archive was never checked.
        file = self.root / 'decoy.tar.gz'
        file.write_bytes(other)
        self.checksum.write_text(hashlib.sha256(other).hexdigest() + '  ' + str(file) + '\n')
        self.rejected()

    def test_pinned_install_rejects_another_valid_everett_version(self):
        self.release('echo "everett 9.0.1"\n')
        self.rejected()

    def test_latest_accepts_another_valid_everett_version(self):
        self.release('echo "everett 9.0.1"\n')
        self.assertEqual(self.install("latest").returncode, 0)
        self.assertIn(b'everett 9.0.1', self.installed.read_bytes())

    def test_failed_activation_preserves_installed_binary(self):
        self.release('echo "everett 9.0.0"\n')
        self.script(self.tools / 'mv', '#!/bin/sh\nexit 8\n')
        self.rejected()

    def test_fresh_install_and_repeated_upgrade(self):
        self.installed.unlink()
        self.release('echo "everett 9.0.0"\necho "revision: fixture"\n')
        for _ in range(2):
            result = self.install()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('installed everett 9.0.0', result.stdout)
            self.assertEqual(subprocess.check_output([str(self.installed), '--version'], text=True), 'everett 9.0.0\nrevision: fixture\n')

    def test_upgrade_keeps_running_previous_binary_alive(self):
        subprocess.run(['cc', '-x', 'c', '-o', str(self.installed), '-'],
                       input='#include <unistd.h>\nint main(void) { sleep(20); return 0; }\n',
                       text=True, check=True, capture_output=True, timeout=20)
        process = subprocess.Popen([str(self.installed)])
        try:
            self.release('echo "everett 9.0.0"\n')
            result = self.install()
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIsNone(process.poll())
            self.assertEqual(subprocess.check_output([str(self.installed), '--version'], text=True), 'everett 9.0.0\n')
        finally:
            process.terminate()
            process.wait(timeout=5)


    @unittest.skipUnless(os.environ.get('EVERETT_TEST_RELEASE_DIR'), 'requires a native release archive')
    def test_install_packaged_native_binary(self):
        release = Path(os.environ['EVERETT_TEST_RELEASE_DIR']).resolve()
        expected_binary = Path(os.environ['EVERETT_VERIFY_BINARY'])
        expected = subprocess.check_output([expected_binary, '--version'], text=True)
        version = 'v' + expected.splitlines()[0].removeprefix('everett ')
        result = self.install(version, release)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.installed.read_bytes(), expected_binary.read_bytes())
        self.assertEqual(subprocess.check_output([self.installed, '--version'], text=True), expected)


class FormulaTests(unittest.TestCase):
    def test_formula_requires_a_valid_manifest_for_every_archive(self):
        targets = ('aarch64-apple-darwin', 'x86_64-apple-darwin',
                   'aarch64-unknown-linux-musl', 'x86_64-unknown-linux-musl')
        with tempfile.TemporaryDirectory() as directory:
            paths = [Path(directory) / f'everett-{target}.tar.gz.sha256' for target in targets]
            for index, path in enumerate(paths, 1):
                path.write_text(f'{str(index) * 64}  {path.stem}\n')
            command = ['sh', FORMULA, '2.5.0', directory]
            valid = subprocess.run(command, capture_output=True, text=True, check=True, timeout=15)
            for index in range(1, len(targets) + 1):
                self.assertIn(f'sha256 "{str(index) * 64}"', valid.stdout)
            for path in paths:
                with self.subTest(missing=path.name):
                    manifest = path.read_text()
                    path.unlink()
                    result = subprocess.run(command, capture_output=True, text=True, timeout=15)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(result.stdout, '')
                    path.write_text(manifest)


if __name__ == '__main__':
    unittest.main()
