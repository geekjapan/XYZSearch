"""Synthetic evidence. The holdout corpus never participates in these tests."""
from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import eval_extended as evaluation
from index_update import fingerprint
import test_evaluate_search as mock


EN, JA, OTHER = ('https://manual.example/' + path for path in ['en/index', 'ja/index', 'other'])


def question(key, lang, needs, kind='natural', split='holdout'):
    return dict(id=key, family=key, split=split, lang=lang, theme='manual', kind=kind,
                query='find ' + key, source='https://manual.example/', needs=needs)


EN_NEED = dict(lang='en', urls=[EN], evidence=['unused', 'basic guide'])
JA_NEED = dict(lang='ja', urls=[JA], evidence=['入門'])
ROWS = [
    question('intro', 'en', [EN_NEED]),
    question('overview', 'ja', [JA_NEED]),
    question('compare', 'mixed', [EN_NEED, JA_NEED], 'multi'),
    question('absent', 'en', [], 'noanswer'),
]


class Extended(unittest.TestCase):
    server = mock.Quality.server

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.docs = [
            dict(url=EN, lang='en', title='ＢＡＳＩＣ\n GUIDE', body='English documentation'),
            dict(url=JA, lang='ja', title='資料', body='日本語の入門'),
            dict(url=OTHER, lang='en', title='First', body='Unrelated'),
        ]
        catalog = {row['url']: dict(lang=row['lang'], hash=fingerprint(row)) for row in self.docs}
        (self.root / 'inventory').write_text(json.dumps(catalog))
        for row in self.docs:
            with (self.root / row['lang']).open('a') as file:
                print(json.dumps(row), file=file)
        self.answers = {'find intro': [EN], 'find overview': [OTHER, JA],
                        'find compare': [JA, OTHER, EN], 'find absent': []}
        self.endpoint = self.server(lambda b: mock.results(*self.answers[b['query']]))

    def run_evaluation(self, rows=ROWS, *options, code=0):
        questions = self.root / 'questions'
        questions.write_text(''.join(json.dumps(row) + '\n' for row in rows))
        args = ['--questions', str(questions), '--inventory', str(self.root / 'inventory'),
                '--pages', str(self.root / 'en'), '--pages', str(self.root / 'ja'),
                '--candidate', self.endpoint.base, '--split', 'holdout', *options]
        with patch.dict(os.environ, XYZ_MCP_TOKEN='private-token'), redirect_stdout(StringIO()) as output:
            result = evaluation.main(args)
        self.assertEqual(result, code, output.getvalue()[:300])
        for value in ['sensitive text', 'private-token', 'English documentation', 'find compare']:
            self.assertNotIn(value, output.getvalue())
        return json.loads(output.getvalue())

    def test_all_needs_rank_language_and_empty_returns(self):
        report = self.run_evaluation(ROWS, '--repeat', '2')
        self.assertEqual(len(self.endpoint.calls), 8)
        for _, _, body in self.endpoint.calls:
            self.assertEqual((body['mode'], body['limit']), ('local', 10))
        self.assertTrue(report['stable'])
        self.assertEqual(report['rows']['compare']['rank'], 3)
        self.assertEqual(report['rows']['compare']['matched'], 2)
        group = report['metrics']['theme']['manual']
        self.assertEqual((group['questions'], group['at_1'], group['at_5']), (4, 2, 4))
        self.assertEqual((group['language_10'], group['answerable']), (3, 3))
        self.assertEqual((group['matched_needs'], group['needs']), (4, 4))
        self.assertAlmostEqual(group['mrr_10'], (1 + .5 + 1/3) / 3, places=5)
        self.assertEqual(group['empty_correct'], 1)
        self.assertEqual(len(report['timings']), 2)

    def test_an_english_gain_must_not_hide_a_japanese_drop(self):
        self.answers['find intro'] = [OTHER, EN]
        first = self.run_evaluation()
        prior = self.root / 'prior'
        prior.write_text(json.dumps(first))
        self.answers.update({'find intro': [EN], 'find overview': [OTHER]})
        report = self.run_evaluation(ROWS, '--previous', str(prior), code=1)
        self.assertIn('ja:at_5', report['regressions'])
        self.assertNotIn('en:at_5', report['regressions'])
        self.assertEqual(report['metrics']['lang']['ja']['misses'], 1)

    def test_no_credit_for_unknown_status_missing_urls_or_communication_errors(self):
        for answer in [mock.legacy_results(), mock.results('https://unknown.example/'),
                       (500, {}), (200, dict(success=True, fallbackUsed=False, data=None))]:
            self.endpoint.answer = lambda _body: answer
            result = self.run_evaluation(code=1)
            group = result['metrics']['all']
            self.assertEqual((group['errors'], group['at_5'], group['empty_correct']), (4, 0, 0))
        with patch('eval_extended.request', side_effect=TimeoutError):
            self.assertEqual(self.run_evaluation(code=1)['metrics']['all']['errors'], 4)

    def test_fallback_aborts_future_requests_without_credit(self):
        self.endpoint.answer = lambda _: (200, dict(success=True, fallbackUsed=True))
        report = self.run_evaluation(code=1)
        self.assertEqual(len(self.endpoint.calls), 1)
        overall = report['metrics']['all']
        self.assertEqual((overall['external'], overall['attempted'], overall['errors']), (1, 1, 4))
        self.assertEqual(overall['at_5'], 0)

    def test_bad_answers_and_cross_partition_leakage_fail_before_fetch(self):
        for bad in [
            dict(ROWS[0], query='Ｐython tutorial'),
            dict(ROWS[0], needs=[dict(EN_NEED, evidence=['not in these documents'])]),
            dict(ROWS[0], needs=[dict(EN_NEED, urls=['https://unknown.example/'])]),
            dict(ROWS[0], needs=[dict(EN_NEED, lang='ja')]),
            dict(ROWS[2], needs=[EN_NEED, EN_NEED]),
            dict(ROWS[0], split='tune', family='overview'),
            dict(ROWS[0], split='tune', family='other'),
            dict(ROWS[3], id='copy', split='tune', family='new', lang='ja'),
            dict(ROWS[0], source='https://user:pass@manual.example/'),
            dict(ROWS[0], source='https://127.0.0.1/'),
            dict(ROWS[0], source='https://server.internal/'),
            dict(ROWS[2], needs=[dict(EN_NEED, urls=[EN, EN]), JA_NEED]),
        ]:
            result = self.run_evaluation([bad, *ROWS[1:]], code=1)
            self.assertIn('invalid', result)
        self.assertFalse(self.endpoint.calls)
        row = dict(self.docs[1], body='入門 but stale')
        (self.root / 'ja').write_text(json.dumps(row) + '\n')
        self.assertIn('invalid', self.run_evaluation(code=1))

    def test_alternatives_are_not_double_counted(self):
        flexible = dict(EN_NEED, urls=[EN, OTHER], evidence=['English documentation', 'First'])
        row = question('compare', 'en', [flexible, EN_NEED], kind='multi')
        self.answers['find compare'] = [EN]
        report = self.run_evaluation([row])
        group = report['metrics']['all']
        self.assertEqual((group['matched_needs'], group['complete_evidence'], group['at_5']), (1, 0, 0))
        self.answers['find compare'] = [EN, OTHER]
        report = self.run_evaluation([row])
        self.assertEqual(report['rows']['compare']['rank'], 2)
        self.assertEqual(report['metrics']['all']['complete_evidence'], 1)

    def test_reject_inconsistent_previous_ranks_even_if_aggregate_claims_match(self):
        report = self.run_evaluation()
        report['rows']['intro']['rank'] = True
        prior = self.root / 'prior'
        prior.write_text(json.dumps(report))
        self.assertIn('invalid', self.run_evaluation(ROWS, '--previous', str(prior), code=1))
        self.assertEqual(len(self.endpoint.calls), 4)

    def test_full_run_requires_500_cases_and_all_kinds(self):
        path = self.root / 'all'
        rows = []
        kinds = sorted(evaluation.KINDS)
        for n in range(410):
            kind = kinds[n % len(kinds)]
            split = 'tune' if n % 2 == 0 else 'holdout'
            needs = [EN_NEED if split == 'tune' else JA_NEED]
            if kind == 'noanswer':
                needs = []
            if kind == 'multi':
                needs.append(dict(EN_NEED, urls=[OTHER + '/' + str(n)]))
            rows.append(question(f'q{n}', ['en', 'ja', 'mixed'][n % 3], needs, kind, split))
        path.write_text(''.join(json.dumps(row) + '\n' for row in rows[:-1]))
        with self.assertRaises(ValueError):
            evaluation.questions(path, 'all')
        with path.open('a') as file:
            print(json.dumps(rows[-1]), file=file)
        self.assertEqual(len(evaluation.questions(path, 'all')), 500)
        self.assertEqual([len(evaluation.questions(path, split)) for split in ('tune', 'holdout')], [295, 205])

    def test_repeat_detects_a_rank_change_even_with_equal_totals(self):
        saved = self.endpoint.answer
        self.endpoint.answer = lambda b: (
            mock.results(JA, OTHER) if len(self.endpoint.calls) > 4 and b['query'] == 'find overview'
            else saved(b))
        report = self.run_evaluation(ROWS, '--repeat', '2', code=1)
        self.assertFalse(report['stable'])
        self.assertIn('overview', report['changed'])


class FrozenEvaluationTests(unittest.TestCase):
    def test_frozen_evaluation_is_reproducible_without_the_server(self):
        cases = evaluation.questions(evaluation.DEFAULT_QUESTIONS, 'all')
        report = json.loads((Path(__file__).resolve().parents[1] /
                             'docs/evaluation-results.json').read_text())
        self.assertEqual(len(cases), report['metrics']['all']['questions'])
        self.assertEqual(report['metrics'], evaluation.prior_metrics(
            cases, report, evaluation.digest(cases)))
        self.assertGreaterEqual(len(report['timings']), 2)
        self.assertTrue(report['complete'] and report['stable'])
        for run in report['timings']:
            self.assertEqual(run['outcome'], evaluation.digest(report['rows']))
            self.assertEqual((run['errors'], run['external']), (0, 0))


if __name__ == '__main__':
    unittest.main()
