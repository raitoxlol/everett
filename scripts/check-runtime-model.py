#!/usr/bin/env python3
"""Run one implementation-linked model and require each mutant to fail its witness test."""

import argparse
import os
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEST_SUMMARY = re.compile(
    r'test result: (ok|FAILED)\. ([0-9]+) passed; ([0-9]+) failed; '
    r'[0-9]+ ignored; [0-9]+ measured; [0-9]+ filtered out; finished in [0-9]+\.[0-9]+s',
)
DISPATCH_HISTORY = 'inbox::t3_dispatch::model::every_sequential_attempt_history_matches_the_spec'
DELIVERY_OUTCOMES = 'gateway_events::model::delivery_outcomes_match_the_spec_under_every_interference'
TRANSCRIPT_WINDOW = 'session::tests::every_record_fully_inside_an_edge_window_is_read_once'
INBOX_BUDGET = 'mcp::inbox_size_properties::additive_size_matches_the_full_encoder_for_every_prefix'
PROVIDER_JOIN = 'adapters::t3code::tests::provider_join_preserves_each_pair_for_all_null_and_link_combinations'

MODELS = {
    'dispatch': (
        'src/inbox/t3_dispatch.rs', 't3_dispatch::model',
        {
            'confirmed receipt ignored, retry dispatches again': (
                DISPATCH_HISTORY,
                'Some(Some(receipt)) => return Ok((receipt, true)),', 'Some(Some(_)) => {}',
            ),
            'uncertain failure releases the reservation': (
                DISPATCH_HISTORY,
                'Err(failure) if failure.retryable => {', 'Err(failure) => {',
            ),
            'reservation never committed before dispatch': (
                'inbox::t3_dispatch::model::an_attempt_inside_another_attempts_dispatch_window_never_dispatches',
                'reserve.commit().map_err(journal_error)?;', 'drop(reserve);',
            ),
            'unsaved confirmation reported as retryable': (
                DISPATCH_HISTORY,
                'confirmation: {error}")),\n        retryable: false,',
                'confirmation: {error}")),\n        retryable: true,',
            ),
        },
    ),
    'delivery': (
        'src/gateway_events.rs', 'gateway_events::model',
        {
            'a receipt that could not be written is forgotten': (
                DELIVERY_OUTCOMES,
                'if receipt.apply(db).is_err() {', 'if receipt.apply(db).is_err() { receipts.clear(); return Err(storage()); } if false {',
            ),
            'a SQLite-blocked receipt is lost on restart': (
                DELIVERY_OUTCOMES,
                'if journal.as_ref().is_some_and(|directory| receipt.save(directory).is_ok()) {',
                'if journal.is_none() {',
            ),
            'a stale receipt completes a newer claim': (
                'gateway_events::model::fallback_replay_is_idempotent_and_only_completes_the_matching_claim',
                'WHERE subscription=?1 AND message=?2 AND claim=?3 AND done=0',
                'WHERE subscription=?1 AND message=?2 AND ?3 IS NOT NULL AND done=0',
            ),
            'delivery sends before saved receipts are flushed': (
                DELIVERY_OUTCOMES,
                'let mut db = self.db.lock().map_err(|_| storage())?;\n        self.flush_acknowledgments(&db, None)?;',
                'let mut db = self.db.lock().map_err(|_| storage())?;',
            ),
            'a late result mutates a refreshed subscription': (
                DELIVERY_OUTCOMES,
                "id=?3 AND revision=?6 AND token IS ?7 AND expires>?8 AND blocked='')",
                "id=?3 AND ?6 IS NOT NULL AND ?7 IS ?7 AND expires>?8 AND blocked='')",
            ),
            'webhook is posted though the claim did not commit': (
                'gateway_events::model::a_claim_that_cannot_commit_posts_nothing',
                'if rows.next().map_err(|_| storage())?.is_some() {\n                    return Err(storage());\n                }',
                'let _ = rows.next();',
            ),
        },
    ),
    'transcript': (
        'src/session.rs', TRANSCRIPT_WINDOW,
        {
            'discard complete head record when its newline sits just outside the window': (
                TRANSCRIPT_WINDOW,
                "if file.read(&mut boundary)? == 0 || boundary[0] != b'\\n' {",
                'if file.read(&mut boundary)? <= 1 {',
            ),
            'discard complete tail record when the preceding byte is a newline': (
                TRANSCRIPT_WINDOW,
                "let start = tail.iter().position(|&byte| byte == b'\\n').map_or(tail.len(), |i| i + 1);",
                "let start = tail.iter().skip(1).position(|&byte| byte == b'\\n').map_or(tail.len(), |i| i + 2);",
            ),
        },
    ),
    'inbox-budget': (
        'src/mcp.rs', INBOX_BUDGET,
        {
            'ignore the framing change when appending a message': (
                INBOX_BUDGET,
                '2 * encoded_inbox_size(session, &[Value::Null])\n        - encoded_inbox_size(session, &[Value::Null, Value::Null])',
                'encoded_inbox_size(session, &[])',
            ),
        },
    ),
    'projection': (
        'src/adapters/t3code.rs', PROVIDER_JOIN,
        {
            'exclude hidden historical provider links': (
                PROVIDER_JOIN,
                'WHERE ({hidden}) AND (p.provider_thread_id', 'WHERE 0 AND ({hidden}) AND (p.provider_thread_id',
            ),
            'return the active hidden link twice': (
                PROVIDER_JOIN,
                ' IS NOT TRUE"', ' IS NOT NULL"',
            ),
        },
    ),
}


def check_run(result, witness):
    terminal_line = result.stdout.rstrip().rpartition('\n')[2]
    summary = TEST_SUMMARY.fullmatch(terminal_line)
    if summary is None:
        return False, 'expected a terminal libtest summary'

    status, passed_text, failed_text = summary.groups()
    passed, failed = int(passed_text), int(failed_text)
    counts = f'{passed} passed, {failed} failed'
    if witness is None:
        return result.returncode == 0 and status == 'ok' and passed > 0 and failed == 0, counts

    # Captured test output follows the first failures heading.
    reports = result.stdout.partition('\nfailures:\n')[0].splitlines()
    ok = (
        result.returncode > 0 and status == 'FAILED' and passed == 0 and failed == 1
        and f'test {witness} ... FAILED' in reports
    )
    return ok, f'{counts}, witness {witness}'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('model', choices=MODELS)
    args = parser.parse_args()
    source, tests, mutants = MODELS[args.model]
    target = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'everett-rs' / 'target')).resolve()
    passed = True
    with tempfile.TemporaryDirectory() as tmp:
        crate = Path(tmp) / 'everett-rs'
        shutil.copytree(ROOT / 'everett-rs', crate, ignore=shutil.ignore_patterns('target'))
        path = crate / source
        original = path.read_text()
        for name, (witness, old, new) in [('unmodified', (None, '', '')), *mutants.items()]:
            if witness is not None:
                assert original.count(old) == 1, f'mutation site moved: {old!r}'
                path.write_text(original.replace(old, new))
            command = ['cargo', 'test', '--locked', '--lib', witness or tests, '--', '--format=pretty']
            if witness is not None:
                command.append('--exact')
            result = subprocess.run(
                command, cwd=crate, capture_output=True, text=True,
                env=dict(os.environ, CARGO_TARGET_DIR=str(target), RUST_TEST_NOCAPTURE='0'),
            )
            ok, detail = check_run(result, witness)
            print(f'{"PASS" if ok else "FAIL"}: {name} ({detail})', flush=True)
            if not ok:
                for output in (result.stderr, result.stdout):
                    if output:
                        print(output[-3000:])
                passed = False
    return 0 if passed else 1


if __name__ == '__main__':
    raise SystemExit(main())
