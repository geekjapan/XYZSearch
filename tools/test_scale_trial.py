"""Safety and measurement checks for a scratch-only scale run."""

import json
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

from scale_trial import (
    check_progress,
    check_selection,
    memory_kib,
    summarize,
    thresholds,
)


class Trial(unittest.TestCase):
    def test_samples_use_nearest_rank_and_combine_all_trials(self):
        stats = summarize(list(range(40, 0, -1)))
        self.assertEqual(stats, {'n': 40, 'p50_ms': 20, 'p95_ms': 38, 'max_ms': 40})
        for bad in ([], [0], [-1], [float('inf')], [float('nan')]):
            with self.assertRaises(ValueError):
                summarize(bad)

    def test_metrics_must_not_mask_a_failed_release(self):
        summary = {'p95_ms': 20.0}
        thresholds(100000, summary, {'stable': True, 'regressions': []})
        with self.assertRaises(ValueError):
            thresholds(100000, summarize([20.0004]), {'stable': True, 'regressions': []})
        for data in ({'stable': False, 'regressions': []}, {'stable': True, 'regressions': ['ja:at_5']}):
            with self.assertRaises(ValueError):
                thresholds(30000, summary, data)
        with self.assertRaises(ValueError):
            thresholds(100000, {'p95_ms': 20.001}, {'stable': True, 'regressions': []})

    def test_selections_cannot_skip_a_step_or_remove_existing_material(self):
        check_selection(19324, 30000, ['https://quotes.toscrape.com/'])
        check_selection(30000, 50000, [])
        check_selection(50000, 100000, [])
        for before, after, removed in (
            (19324, 50000, []),
            (50000, 100000, ['https://docs.example/']),
            (30000, 100000, []),
            (100000, 100000, []),
        ):
            with self.assertRaises(ValueError):
                check_selection(before, after, removed)

    def test_count_only_successful_recrawls_during_the_measurement(self):
        first = {'pages': 18, 'errors': 0, 'robots': 1, 'batches': 1, 'languages': {'ja': 9, 'en': 9}}
        later = {'pages': 36, 'errors': 0, 'robots': 1, 'batches': 2, 'languages': {'ja': 18, 'en': 18}}
        self.assertEqual(check_progress(first, later), 18)
        for update in (
            first,
            dict(later, errors=1),
            dict(later, pages=18),
            dict(later, languages={'ja': 0, 'en': 36}),
            dict(later, batches=3),
            dict(later, languages={'ja': 15, 'en': 21}),
        ):
            with self.assertRaises(ValueError):
                check_progress(first, update)

    def test_only_progress_bracketed_by_search_responses_counts(self):
        from scale_trial import latency

        probes = []
        samples = []

        def measure(*_):
            probes.append(True)
            return {'success': True, 'rank': 1}

        def progress():
            samples.append(len(probes))
            # A batch that ends before the first search must not count.
            n = 5 + len(probes) // 90
            return {
                'pages': 18 * n,
                'errors': 0,
                'robots': 1,
                'batches': n,
                'languages': {'ja': 9 * n, 'en': 9 * n},
            }

        cases = [(['rank'], {}, 'target')] * 90
        with patch('scale_trial.probe', measure), patch('scale_trial.gate.CASES', cases):
            stats = latency(None, None, {'rank': 1}, 5, progress=progress)
        self.assertGreater(samples[0], 0)
        self.assertLess(samples[-1], len(probes))
        self.assertEqual(stats['n'], len(probes))
        self.assertEqual(stats['n'] % 90, 0)
        self.assertEqual(stats['completed_pages'], 36)
        self.assertEqual(stats['overlap_lower_bound'], 18)

    def test_scratch_is_never_created_in_a_source_even_via_alias(self):
        from scale_trial import scratch

        with TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / 'sources'
            source.mkdir()
            alias = root / 'alias'
            alias.symlink_to(source, target_is_directory=True)
            for path in (source, source / 'nested', alias / 'nested', alias):
                with self.assertRaises(ValueError):
                    scratch(path, [source])
            self.assertEqual(list(source.iterdir()), [])
            work = scratch(root / 'fresh', [source])
            self.assertEqual(work.stat().st_mode & 0o777, 0o700)
            with self.assertRaises(ValueError):
                scratch(work, [source])

    def test_a_failed_trial_cannot_be_reused_as_the_next_baseline(self):
        from scale_trial import complete, require_completion

        with TemporaryDirectory() as directory:
            work = Path(directory)
            pending = work / 'pending'
            pending.mkdir()
            for name in ('gate90.json', 'extended618.json', 'inventory.json'):
                (pending / name).write_text('{}')
            with self.assertRaisesRegex(ValueError, 'incomplete'):
                require_completion(pending, 'a' * 64)
            self.assertFalse((work / 'candidate').exists())
            complete(work, 'a' * 64)
            candidate = work / 'candidate'
            require_completion(candidate, 'a' * 64)
            with self.assertRaisesRegex(ValueError, 'changed'):
                require_completion(candidate, 'b' * 64)
            self.assertFalse(pending.exists())
            (candidate / 'gate90.json').write_text('{"passed":false}')
            with self.assertRaisesRegex(ValueError, 'changed'):
                require_completion(candidate, 'a' * 64)

    def test_linux_memory_is_read_from_the_owned_child(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / 'status'
            path.write_text('VmRSS:    100 kB\nVmHWM:    206 kB\n')
            self.assertEqual(memory_kib(path), 206)
            path.write_text(json.dumps({}))
            with self.assertRaises(ValueError):
                memory_kib(path)


if __name__ == '__main__':
    unittest.main()
