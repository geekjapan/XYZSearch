"""Exercise the publisher's exit status against a real loopback search endpoint."""
from contextlib import redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import evaluate_search as quality
import test_evaluate_search as mock
import quality_gate


class Gate(unittest.TestCase):
    server = mock.Quality.server

    def setUp(self):
        self.answers = {}
        for suite in (quality.TARGETS, quality.PYTHON_TARGETS, quality.MIXED_TARGETS):
            for lang, targets in suite.items():
                for urls, questions in targets.items():
                    for question in questions:
                        self.answers[lang, question] = [
                            'https://' + url for url in (urls if isinstance(urls, tuple) else (urls,))]
        self.origin = self.server(lambda b: mock.results(*self.answers[b.get('lang', 'mixed'), b['query']]))
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.file = Path(tmp.name) / 'previous.json'

    def check(self, passed, previous=None):
        args = ['--candidate', self.origin.base]
        if previous is None:
            args.append('--bootstrap')
        else:
            self.file.write_text(json.dumps(previous))
            args.extend(['--previous', str(self.file)])
        with redirect_stdout(StringIO()) as stdout, patch.dict(os.environ, XYZ_MCP_TOKEN='secret-token'):
            self.assertEqual(quality_gate.main(args), 0 if passed else 1)
        raw = stdout.getvalue()
        for private in ('secret-token', 'https:', 'sensitive text', 'Python tutorial'):
            self.assertNotIn(private, raw)
        report = json.loads(raw)
        self.assertIs(report['passed'], passed)
        return report

    def test_all_local_and_one_language_declines_above_floor(self):
        report = self.check(True)
        self.assertEqual(report['hits_at_5'], dict(ja=40, en=40))
        self.assertEqual(report['measured'], 90)
        self.assertGreater(report['p95_ms'], 0)
        self.assertEqual(len(self.origin.calls), 90)
        self.assertTrue(all(auth == 'Bearer secret-token' and b['mode'] == 'local'
                            for _, auth, b in self.origin.calls))
        self.answers['ja', 'Python チュートリアル'] = []
        failed = self.check(False, report)
        self.assertEqual(failed['hits_at_5'], dict(ja=39, en=40))
        self.assertEqual(failed['changes'], [
            dict(case='default.ja.01', before=1, after=0)])
        self.assertIn('ja:regression', failed['failures'])
        self.check(True)

    def test_missing_url_even_when_http_200_and_python_rank_two(self):
        for query in list(quality.TARGETS['en'].values())[0][:3]:
            self.answers['en', query] = ['https://example.org/']
        self.answers['ja', 'JSON エンコーダーとデコーダー'].insert(0, 'https://example.org/')
        self.answers['mixed', 'json'].pop()
        report = self.check(False)
        self.assertEqual(report['measured'], 90)
        self.assertEqual(report['hits_at_5']['en'], 37)
        self.assertEqual(report['python_first'], 39)
        self.assertEqual(report['mixed_both'], 9)
        self.assertEqual(report['ranks']['mixed.en.01'], 0)

    def test_no_credit_for_bad_response_or_timeout_and_fallback_stops(self):
        answer = self.origin.answer
        self.origin.answer = lambda b: mock.legacy_results() if b['query'] == 'Python tutorial' else answer(b)
        self.assertEqual(self.check(False)['measured'], 89)
        self.origin.answer = lambda b: mock.results('bad url') if b['query'] == 'Python tutorial' else answer(b)
        self.assertEqual(self.check(False)['measured'], 89)
        with patch('evaluate_search.request', side_effect=TimeoutError):
            failed = self.check(False)
            self.assertIsNone(failed['p95_ms'])
            self.assertEqual(failed['measured'], 0)
        self.origin.calls.clear()
        self.origin.answer = lambda b: (200, dict(success=True, fallbackUsed=True))
        self.check(False)
        self.assertEqual(len(self.origin.calls), 1)

    def test_incomplete_failed_or_unrelated_previous_report_never_weakens_gate(self):
        good = self.check(True)
        self.origin.calls.clear()
        for bad in [dict(good, passed=False), dict(good, ranks={}), dict(good, benchmark='x'),
                    dict(good, hits_at_5=dict(ja=38, en=38)), [], None]:
            self.check(False, bad if bad is not None else {})
        self.assertEqual(self.origin.calls, [])


if __name__ == '__main__':
    unittest.main()
