"""Regression tests for the evidence required by the runtime model runner."""

import io
import runpy
import subprocess
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

RUNNER = Path(__file__).with_name('check-runtime-model.py')
WITNESS = 'session::tests::every_record_fully_inside_an_edge_window_is_read_once'


def cargo_result(returncode, output='', *, passed=0, failed=0, status='ok'):
    return subprocess.CompletedProcess(
        ['cargo', 'test'], returncode,
        f'{output}\n'
        f'test result: {status}. {passed} passed; {failed} failed; '
        '0 ignored; 0 measured; 918 filtered out; finished in 0.00s\n',
        '',
    )


GREEN = cargo_result(0, f'test {WITNESS} ... ok', passed=1)
WITNESS_FAILED = cargo_result(101, f'test {WITNESS} ... FAILED', failed=1, status='FAILED')


class RuntimeModelTest(unittest.TestCase):
    def run_model(self, runner, model, results):
        output = io.StringIO()
        with (
            patch.object(sys, 'argv', [str(RUNNER), model]),
            patch.object(subprocess, 'run', side_effect=results) as cargo,
            redirect_stdout(output),
        ):
            result = runner['main']()
        return result, output.getvalue(), [call.args[0] for call in cargo.call_args_list]

    def run_transcript(self, baseline=GREEN, first_mutant=WITNESS_FAILED):
        result, output, _ = self.run_model(
            runpy.run_path(str(RUNNER)), 'transcript', [baseline, first_mutant, WITNESS_FAILED],
        )
        return result, output

    def test_uses_the_model_filter_and_exact_mutation_witnesses(self):
        runner = runpy.run_path(str(RUNNER))
        for model, (_, test_filter, mutants) in runner['MODELS'].items():
            with self.subTest(model=model):
                witnesses = [witness for witness, _, _ in mutants.values()]
                failures = [
                    cargo_result(101, f'test {witness} ... FAILED', failed=1, status='FAILED')
                    for witness in witnesses
                ]
                result, output, commands = self.run_model(runner, model, [GREEN, *failures])
                cargo_test = ['cargo', 'test', '--locked', '--lib']
                libtest_args = ['--', '--format=pretty']
                baseline_command = [*cargo_test, test_filter, *libtest_args]
                mutant_commands = [
                    [*cargo_test, witness, *libtest_args, '--exact'] for witness in witnesses
                ]
                self.assertEqual(commands, [baseline_command, *mutant_commands])
                self.assertEqual(result, 0, output)

    def test_accepts_a_passing_baseline_and_failing_witnesses(self):
        result, output = self.run_transcript()
        self.assertEqual(result, 0, output)

    def test_ten_passing_tests_do_not_look_like_zero(self):
        result, output = self.run_transcript(baseline=cargo_result(0, passed=10))
        self.assertEqual(result, 0, output)

    def test_requires_a_terminal_summary_after_captured_output(self):
        fake_summary = cargo_result(101, failed=1, status='FAILED').stdout.strip()
        output_before_summary = (
            f'test {WITNESS} ... FAILED\n\nfailures:\n\n'
            f'---- {WITNESS} stdout ----\nthread panicked:\n{fake_summary}\n\n'
            f'failures:\n    {WITNESS}\n'
        )
        with self.subTest(terminal_summary=True):
            mutant = cargo_result(101, output_before_summary, failed=1, status='FAILED')
            result, output = self.run_transcript(first_mutant=mutant)
            self.assertEqual(result, 0, output)
        with self.subTest(terminal_summary=False):
            mutant = subprocess.CompletedProcess(['cargo', 'test'], 101, output_before_summary, '')
            result, output = self.run_transcript(first_mutant=mutant)
            self.assertEqual(result, 1, output)
            self.assertIn('FAIL: discard complete head record', output)

    def test_rejects_a_baseline_without_a_passing_test(self):
        for baseline in (cargo_result(0), subprocess.CompletedProcess([], 0, '', '')):
            with self.subTest(baseline=baseline.stdout):
                result, output = self.run_transcript(baseline=baseline)
                self.assertEqual(result, 1, output)
                self.assertIn('FAIL: unmodified', output)

    def test_rejects_a_mutant_without_its_failed_witness(self):
        for mutant in (
            cargo_result(101, f'test {WITNESS}_other ... FAILED', failed=1, status='FAILED'),
            cargo_result(101, f'test {WITNESS} ... ok\ntest unrelated ... FAILED',
                         passed=1, failed=1, status='FAILED'),
            cargo_result(101, f'test unrelated ... FAILED\n\nfailures:\n\n'
                         f'---- unrelated stdout ----\ntest {WITNESS} ... FAILED',
                         failed=1, status='FAILED'),
            cargo_result(101, f'test {WITNESS} ... FAILED', status='FAILED'),
            cargo_result(0),
            subprocess.CompletedProcess([], 101, '', 'error: could not compile everett'),
        ):
            with self.subTest(mutant=mutant.stdout or mutant.stderr):
                result, output = self.run_transcript(first_mutant=mutant)
                self.assertEqual(result, 1, output)
                self.assertIn('FAIL: discard complete head record', output)


if __name__ == '__main__':
    unittest.main()
