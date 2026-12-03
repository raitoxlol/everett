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
    def run_transcript(self, baseline=GREEN, first_mutant=WITNESS_FAILED):
        output = io.StringIO()
        runner = runpy.run_path(str(RUNNER))
        with (
            patch.object(sys, 'argv', [str(RUNNER), 'transcript']),
            patch.object(subprocess, 'run', side_effect=[baseline, first_mutant, WITNESS_FAILED]),
            redirect_stdout(output),
        ):
            result = runner['main']()
        return result, output.getvalue()

    def test_accepts_a_passing_baseline_and_failing_witnesses(self):
        result, output = self.run_transcript()
        self.assertEqual(result, 0, output)

    def test_ten_passing_tests_do_not_look_like_zero(self):
        result, output = self.run_transcript(baseline=cargo_result(0, passed=10))
        self.assertEqual(result, 0, output)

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
