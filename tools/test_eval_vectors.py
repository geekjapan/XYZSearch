"""Comparison blockers use the held-out natural language rows and both languages."""
import copy
import json
from pathlib import Path
import unittest

from eval_vectors import eligibility, metrics
from test_eval_extended import ROWS


class Comparison(unittest.TestCase):
    def setUp(self):
        legacy = json.loads((Path(__file__).resolve().parents[1] / 'docs/quality-gate-results.json').read_text())['rust']
        self.baseline = metrics(ROWS, {
            q['id']: dict(rank=len(q['needs']), matched=len(q['needs']), languages=bool(q['needs']),
                          empty=not q['needs']) for q in ROWS})
        self.baseline['tune'] = copy.deepcopy(self.baseline['holdout'])
        self.baseline['legacy'] = legacy
        self.baseline['holdout']['kind']['natural']['mrr_10'] = .75
        self.candidate = copy.deepcopy(self.baseline)
        self.candidate['holdout']['kind']['natural']['mrr_10'] = .8

    def test_natural_improvement_cannot_mask_one_language_or_legacy_loss(self):
        self.assertEqual(eligibility(self.baseline, self.candidate), [])
        self.candidate['holdout']['lang']['ja']['at_5'] -= 1
        self.candidate['legacy']['python_first'] -= 1
        blockers = eligibility(self.baseline, self.candidate)
        self.assertIn('holdout.ja.at_5', blockers)
        self.assertIn('python:expected_first', blockers)

    def test_tuning_is_never_adoption_evidence(self):
        self.assertIn('holdout.natural.mrr_10', eligibility(self.baseline, self.baseline))
        self.candidate.pop('holdout')
        self.assertIn('incomplete_partitions', eligibility(self.baseline, self.candidate))


if __name__ == '__main__':
    unittest.main()
