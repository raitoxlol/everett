#!/usr/bin/env python3
"""Produce a candidate bug-fix inventory and show where historical checks exist."""

import argparse
import csv
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIX = re.compile(r"\b(?:fix(?:es|ed)?|bug(?:fix)?|regress(?:ion)?|edge cases?|hardening|race)\b", re.I)
PROPERTIES = {
    '9b50817': 'release::only_a_unique_match_at_the_highest_recipient_tier_resolves; ambiguous cards',
    '19ec7f3': 'core::learn_project_scope_reaches_repo_root_from_deep_directories',
    'a8d5f13': 'events::event_timestamps_round_trip_exactly',
    'a8d4238': 'provider_join_preserves_each_pair_for_all_null_and_link_combinations; t3code integration',
    'c081ea2': 'devin::cli_lists_devin_sessions_with_one_activity_column',
    'efdad1e': 'inbox_claim::overlapping_claims_partition_the_inbox_between_readers; duplicate-row selection',
    '3c07155': 't3_dispatch::model',
    '5f8ab0a': 'gateway_events::model',
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('revision', nargs='?', default='v2.5.0')
    args = parser.parse_args()
    history = subprocess.check_output(
        ['git', 'log', '--diff-merges=first-parent', '--format=%x1e%H%x1f%s', '--name-only', args.revision, '--'],
        cwd=ROOT, text=True,
    )
    output = csv.writer(sys.stdout, delimiter='\t', lineterminator='\n')
    output.writerow(['commit', 'subject', 'changed test paths', 'known property check'])
    for record in history.split('\x1e'):
        lines = record.splitlines()
        if not lines:
            continue
        commit, subject = lines[0].split('\x1f', 1)
        property_check = PROPERTIES.get(commit[:7], "")
        if not (FIX.search(subject) or property_check):
            continue
        tests = [path for path in lines[1:] if re.search(r'(^|/)(?:tests?|fixtures)/|test_.*\.py$', path)]
        output.writerow([commit, subject, ' '.join(tests), property_check])


if __name__ == '__main__':
    main()
