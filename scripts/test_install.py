"""Exercise the public installer and formula with isolated release files."""
import hashlib
import os
import re
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest
import zipfile

INSTALLER = Path(__file__).resolve().parents[1] / 'install.sh'
WINDOWS_INSTALLER = INSTALLER.parent / 'install.ps1'
FORMULA = INSTALLER.parent / 'scripts/render_formula.sh'
PWSH = os.environ.get('EVERETT_TEST_PWSH') or shutil.which('pwsh')
NEXT_COMMANDS = ['everett onboard --yes --no-backfill', 'everett doctor']
# A stand-in binary that reports the arguments of every command after --version.
FAKE_EVERETT = 'if [ "$1" = --version ]; then echo "everett 9.0.0"; else echo "ran $*"; fi\n'


def printed_commands(output):
    """The copyable commands are the two-space indented lines of installer output."""
    return [line.strip() for line in output.splitlines() if line.startswith('  ')]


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

    def base_path(self, *first):
        return ':'.join([*map(str, first), str(self.tools), '/usr/bin', '/bin'])

    def install(self, version="v9.0.0", release=None, path=None, default_dir=False):
        env = {'HOME': str(self.home), 'PATH': path or self.base_path(), 'EVERETT_VERSION': version, 'EVERETT_INSTALL_DIR': str(self.destination), 'INSTALL_TEST_RELEASE': str(release or self.root)}
        if default_dir:
            del env['EVERETT_INSTALL_DIR']
        if 'TMPDIR' in os.environ:
            env['TMPDIR'] = os.environ['TMPDIR']
        result = subprocess.run(['sh', str(INSTALLER)], env=env, capture_output=True, text=True, timeout=15)
        self.assertFalse(list(self.destination.glob('.everett-install.*')), 'staging files leaked')
        return result

    def paste(self, output, path=None):
        """Run the printed commands in a fresh shell, as a user who pastes them would."""
        commands = '\n'.join(printed_commands(output))
        return subprocess.run(['sh', '-euc', commands], env={'HOME': str(self.home), 'PATH': path or self.base_path()}, capture_output=True, text=True, timeout=15)

    def assert_pasted_commands_run_new_binary(self, output, path=None):
        self.assertEqual(printed_commands(output)[-2:], NEXT_COMMANDS, output)
        pasted = self.paste(output, path)
        self.assertEqual(pasted.returncode, 0, pasted.stderr)
        self.assertEqual(pasted.stdout, 'ran onboard --yes --no-backfill\nran doctor\n', output)

    def test_next_steps_follow_the_installed_command_set(self):
        self.release('if [ "$1" = --help ]; then echo "  everett setup    Configure agents"; exit 0; fi\n' + FAKE_EVERETT)
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        pasted = self.paste(result.stdout)
        self.assertEqual(pasted.returncode, 0, pasted.stderr)
        self.assertEqual(pasted.stdout, 'ran setup --yes --no-backfill\nran setup doctor\n')

    def test_next_steps_when_install_dir_is_not_on_path(self):
        self.release(FAKE_EVERETT)
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('not on your PATH', result.stdout)
        self.assert_pasted_commands_run_new_binary(result.stdout)

    def test_next_steps_when_install_dir_is_already_on_path(self):
        self.release(FAKE_EVERETT)
        for entry in [str(self.destination), str(self.destination) + '/']:
            with self.subTest(entry=entry):
                path = self.base_path(entry)
                result = self.install(path=path)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(printed_commands(result.stdout), NEXT_COMMANDS, result.stdout)
                self.assert_pasted_commands_run_new_binary(result.stdout, path)

    def test_next_steps_skip_an_everett_that_shadows_the_install(self):
        self.release(FAKE_EVERETT)
        other = self.root / 'other'
        other.mkdir()
        self.script(other / 'everett', '#!/bin/sh\necho "old everett"\n')
        path = self.base_path(other, self.destination)
        result = self.install(path=path)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(str(other / 'everett'), result.stdout)
        self.assert_pasted_commands_run_new_binary(result.stdout, path)

    def test_next_steps_quote_an_awkward_install_dir(self):
        self.destination = self.root / "it's $HOME `here`"
        self.destination.mkdir()
        self.release(FAKE_EVERETT)
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_pasted_commands_run_new_binary(result.stdout)

    def test_next_steps_for_default_dir_use_home_variable(self):
        self.release(FAKE_EVERETT)
        self.destination = self.home / '.local/bin'
        result = self.install(default_dir=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('export PATH="$HOME/.local/bin:$PATH"', printed_commands(result.stdout))
        self.assert_pasted_commands_run_new_binary(result.stdout)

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
            # A multi-line --version must not split the destination off its line.
            self.assertIn(f'installed everett 9.0.0 to {self.installed}\n', result.stdout)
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


class WindowsInstallerStaticTests(unittest.TestCase):
    def test_path_refresh_uses_a_real_dotnet_null_for_unique_variables(self):
        text = WINDOWS_INSTALLER.read_text()
        refreshes = re.findall(
            r"SetEnvironmentVariable\((\$name|`\$refresh)\s*,\s*([^,]+)\s*,\s*'User'\)",
            text,
        )
        expected = '[System.Management.Automation.Language.NullString]::Value'
        self.assertEqual(refreshes, [('$name', expected), ('`$refresh', expected)])
        clears = re.findall(r"SetEnvironmentVariable\('([A-Za-z0-9_]+)'\s*,\s*\$null\s*,\s*'User'\)", text)
        self.assertEqual(clears, [])


@unittest.skipUnless(PWSH and os.name == 'posix', 'requires pwsh; the real Windows checks run in rust.yml')
class WindowsInstallerOutputTests(unittest.TestCase):
    """install.ps1 under pwsh, with a shell script standing in for everett.exe."""

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.destination = self.root / "it's installed"
        self.archive = self.root / 'everett-x86_64-pc-windows-msvc.zip'
        entry = zipfile.ZipInfo('everett-x86_64-pc-windows-msvc/everett.exe')
        entry.external_attr = 0o100755 << 16
        with zipfile.ZipFile(self.archive, 'w') as stream:
            stream.writestr(entry, '#!/bin/sh\n' + FAKE_EVERETT)
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        Path(str(self.archive) + '.sha256').write_text(f'{digest}  {self.archive.name}\n')

    def pwsh(self, arguments, *first):
        env = {'HOME': str(self.root), 'PATH': ':'.join([*map(str, first), '/usr/bin', '/bin']), 'POWERSHELL_TELEMETRY_OPTOUT': '1', 'POWERSHELL_UPDATECHECK': 'Off'}
        if 'TMPDIR' in os.environ:
            env['TMPDIR'] = os.environ['TMPDIR']
        return subprocess.run([PWSH, '-NoProfile', '-NonInteractive', *arguments], env=env, capture_output=True, text=True, timeout=90)

    def install(self, *extra, path=()):
        return self.pwsh(['-File', str(WINDOWS_INSTALLER), '-Archive', str(self.archive), '-InstallDir', str(self.destination), *extra], *path)

    def test_next_steps_when_install_dir_is_not_on_path(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('not on your PATH', result.stdout)
        self.assertIn('-AddToPath', result.stdout)
        commands = printed_commands(result.stdout)
        self.assertEqual(commands[-2:], NEXT_COMMANDS, result.stdout)
        self.assertEqual(len(commands), 3, result.stdout)
        found = self.pwsh(['-Command', commands[0] + '; (Get-Command everett.exe -CommandType Application).Source'])
        self.assertEqual(found.stdout.strip(), str(self.destination / 'everett.exe'), found.stderr)

    def test_next_steps_when_install_dir_is_already_on_path(self):
        result = self.install(path=[self.destination])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(printed_commands(result.stdout), NEXT_COMMANDS, result.stdout)
        self.assertNotIn('-AddToPath', result.stdout)

    def test_user_path_append_is_idempotent_and_keeps_variables(self):
        # The real function from install.ps1, run against an in-memory stand-in for HKCU\Environment.
        script = r'''
$ErrorActionPreference = 'Stop'
$ast = [System.Management.Automation.Language.Parser]::ParseFile('INSTALLER', [ref]$null, [ref]$null)
foreach ($function in $ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $false)) { Invoke-Expression $function.Extent.Text }
$env:EVERETT_FAKE = 'C:\Users\me'
foreach ($start in @($null, '', 'C:\a;%EVERETT_FAKE%\x;', 'C:\a;;', 'C:\a', 'C:\a;%EVERETT_FAKE%\bin\', 'c:\users\ME\BIN')) {
    $key = [pscustomobject]@{ value = $start; kind = 'String'; writes = 0 }
    $key | Add-Member ScriptMethod GetValue { param($name, $default, $options) if ($null -eq $this.value) { $default } else { $this.value } }
    $key | Add-Member ScriptMethod GetValueNames { if ($null -eq $this.value) { @() } else { @('Path') } }
    $key | Add-Member ScriptMethod GetValueKind { param($name) $this.kind }
    $key | Add-Member ScriptMethod SetValue { param($name, $value, $kind) $this.value = $value; $this.kind = "$kind"; $this.writes++ }
    $first = Add-PathEntry $key 'C:\Users\me\bin'
    $second = Add-PathEntry $key 'C:\Users\me\bin'
    "$($null -ne $first) $($null -ne $second) $($key.writes) $($key.kind) $($key.value)"
}
'''.replace('INSTALLER', str(WINDOWS_INSTALLER).replace("'", "''"))
        path = self.root / 'path-entry.ps1'
        path.write_text(script)
        result = self.pwsh(['-File', str(path)])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [
            r'True False 1 ExpandString C:\Users\me\bin',
            r'True False 1 String C:\Users\me\bin',
            r'True False 1 String C:\a;%EVERETT_FAKE%\x;C:\Users\me\bin',
            r'True False 1 String C:\a;;C:\Users\me\bin',
            r'True False 1 String C:\a;C:\Users\me\bin',
            r'False False 0 String C:\a;%EVERETT_FAKE%\bin' + '\\',
            r'False False 0 String c:\users\ME\BIN',
        ])

    def run_installer_functions(self, body):
        """Load install.ps1's functions and run body with a fake user Environment key."""
        script = r"""
$ErrorActionPreference = 'Stop'
$ast = [System.Management.Automation.Language.Parser]::ParseFile('INSTALLER', [ref]$null, [ref]$null)
foreach ($f in $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $false)) { Invoke-Expression $f.Extent.Text }
function New-FakeKey($Value, $Kind) {
    $k = [pscustomobject]@{ value = $Value; kind = $Kind }
    $k | Add-Member ScriptMethod GetValue { param($name, $default, $options) if ($null -eq $this.value) { $default } else { $this.value } }
    $k | Add-Member ScriptMethod GetValueNames { if ($null -eq $this.value) { @() } else { @('Path') } }
    $k | Add-Member ScriptMethod GetValueKind { param($name) if ($null -eq $this.value) { throw 'no Path value' } else { $this.kind } }
    $k | Add-Member ScriptMethod SetValue { param($name, $value, $kind) $this.value = [string] $value; $this.kind = "$kind" }
    $k | Add-Member ScriptMethod DeleteValue { param($name) if ($null -eq $this.value) { throw 'no Path value' } else { $this.value = $null } }
    return $k
}
# Install into a fake key, optionally edit PATH, then paste each printed rollback line on its own.
function Test-Undo($Folder, $Start, $Kind, [scriptblock] $Edit) {
    $fake = New-FakeKey $Start $Kind
    $change = Add-PathEntry $fake $Folder
    if ($Edit) { & $Edit $fake }
    $lines = Get-PathRollback $Folder $change
    $env:PATH = $env:PATH
    foreach ($line in $lines) {
        if ($line -like '*OpenSubKey*') { $key = $fake; continue }
        if ($line -like '*EVERETT_PATH_REFRESH*' -or $line -like '*SetEnvironmentVariable*') { continue }
        $global:Error.Clear(); Invoke-Expression $line
        if ($global:Error.Count) { throw "line failed: $line" }
    }
    $shown = if ($null -eq $fake.value) { '<none>' } else { "$($fake.kind) $($fake.value)" }
    return $shown
}
BODY
""".replace('INSTALLER', str(WINDOWS_INSTALLER).replace("'", "''")).replace('BODY', body)
        path = self.root / 'rollback.ps1'
        path.write_text(script)
        result = self.pwsh(['-File', str(path)])
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        return result.stdout.splitlines()

    def test_printed_rollback_restores_or_only_removes_the_install_folder(self):
        lines = self.run_installer_functions(r"""
$e = 'C:\Everett'
Test-Undo $e 'C:\A;;' 'String' $null
Test-Undo $e $null $null $null
Test-Undo $e '' 'ExpandString' $null
Test-Undo $e '%USERPROFILE%\x' 'ExpandString' $null
Test-Undo "it's C:\E`u{2019}v" 'C:\A' 'String' $null
# Edited after install: only entries naming the folder go; everything else stays as written.
Test-Undo $e 'C:\A;;' 'String' { param($k) $k.value = 'C:\B;C:\Everett' }
Test-Undo '\\server\share\Everett' 'C:\A' 'String' { param($k) $k.value = 'C:\tools\\server\share\Everett' }
Test-Undo $e 'C:\A' 'String' { param($k) $k.value = "C:\Ever`u{00AD}ett;C:\A;c:\everett\;C:\Everett" }
Test-Undo $e 'C:\A' 'String' { param($k) $k.value = 'C:\A;C:\Everett;C:\Z' }
# Another writer adds an entry, or the value type changes after install: keep that change.
Test-Undo $e 'C:\A' 'String' { param($k) $k.value = 'C:\A;C:\Everett;C:\UserEdit' }
Test-Undo $e 'C:\A' 'String' { param($k) $k.kind = 'ExpandString' }
# Already undone by hand: nothing to do and no error.
Test-Undo $e $null $null { param($k) $k.value = $null }
Test-Undo $e 'C:\A' 'String' { param($k) $k.value = 'C:\A' }
""")
        self.assertEqual(lines, [
            r'String C:\A;;',
            '<none>',
            'ExpandString ',
            r'ExpandString %USERPROFILE%\x',
            r'String C:\A',
            r'String C:\B',
            r'String C:\tools\\server\share\Everett',
            'String C:\\Ever\u00adett;C:\\A',
            r'String C:\A;C:\Z',
            r'String C:\A;C:\UserEdit',
            r'ExpandString C:\A',
            '<none>',
            r'String C:\A',
        ])

    def test_swap_retries_only_while_the_executable_is_in_use(self):
        # Windows reports these through .NET as IOException HResults, wrapped by PowerShell's method call.
        lines = self.run_installer_functions(r"""
function New-Failure($Inner) { [System.Management.Automation.MethodInvocationException]::new('Exception calling "Replace"', $Inner) }
function New-Win32([int] $Code) { [System.IO.IOException]::new("Win32 error $Code", [int](0x80070000 -bor $Code)) }
function Try-Swap([int] $FailFor, $Failure, [int] $Timeout = 5000) {
    $script:tries = 0
    try {
        $result = Invoke-WhileFileInUse 'C:\Everett\everett.exe' { $script:tries++; if ($script:tries -le $FailFor) { throw $Failure }; 'swapped' } $Timeout
        "$result after $script:tries"
    } catch {
        "failed after $script:tries`: $($_.Exception.Message)"
    }
}
# Sharing, lock and ReplaceFile in-use errors clear up and the swap goes through.
Try-Swap 2 (New-Failure (New-Win32 32))
Try-Swap 1 (New-Failure (New-Win32 33))
Try-Swap 1 (New-Failure (New-Win32 1175))
Try-Swap 1 (New-Win32 1176)
# Still in use at the deadline: stop with a clear message and keep the original error.
Try-Swap 1000 (New-Failure (New-Win32 32)) 500
# Anything else is not retried.
Try-Swap 5 (New-Failure (New-Win32 5))
Try-Swap 5 (New-Failure ([System.IO.FileNotFoundException]::new('gone')))
Try-Swap 5 (New-Failure ([System.UnauthorizedAccessException]::new('denied')))
Try-Swap 5 ([System.InvalidOperationException]::new('bad'))
""")
        self.assertEqual(lines[:4], ['swapped after 3', 'swapped after 2', 'swapped after 2', 'swapped after 2'])
        self.assertRegex(lines[4], r'^failed after ([2-9]|\d\d+): Could not install C:\\Everett\\everett\.exe: it is still in use by another process after 0 seconds\. .*\(Win32 error 32\)$')
        self.assertEqual(lines[5:], [
            'failed after 1: Exception calling "Replace"',
            'failed after 1: Exception calling "Replace"',
            'failed after 1: Exception calling "Replace"',
            'failed after 1: bad',
        ])

    def test_duplicate_check_is_ordinal(self):
        lines = self.run_installer_functions(r"""
$fake = New-FakeKey "C:\Ever`u{00AD}ett" 'String'
$null -ne (Add-PathEntry $fake 'C:\Everett')
$fake.value
""")
        self.assertEqual(lines, ['True', 'C:\\Ever\u00adett;C:\\Everett'])

    def test_add_to_path_is_refused_before_installing_off_windows(self):
        result = self.install('-AddToPath')
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('only supported on Windows', result.stderr + result.stdout)
        self.assertFalse((self.destination / 'everett.exe').exists())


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
