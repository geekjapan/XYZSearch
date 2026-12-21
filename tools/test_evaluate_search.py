"""Check the search quality report against loopback /v2/search responses."""
from contextlib import redirect_stderr, redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
from io import StringIO
import json
import os
import sys
from threading import Thread
import unittest
from unittest.mock import patch


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.calls.append((self.path, self.headers.get('Authorization'), body))
        status, reply = self.server.answer(body)
        self.send_response(status)
        self.end_headers()
        self.wfile.write(json.dumps(reply).encode())


def results(*urls):
    return 200, dict(success=True, fallbackUsed=False, data=dict(web=[
        dict(url=url, title='sensitive text') for url in urls]))


def legacy_results(*urls):
    status, reply = results(*urls)
    del reply['fallbackUsed']
    return status, reply


class Quality(unittest.TestCase):
    def server(self, answer):
        server = HTTPServer(('127.0.0.1', 0), Handler)
        server.calls = []
        server.answer = answer
        server.base = f'http://127.0.0.1:{server.server_port}'
        self.addCleanup(server.server_close)
        thread = Thread(target=server.serve_forever, args=(.01,))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        return server

    def evaluate(self, candidate, baseline=None, code=0, suite=None):
        import evaluate_search
        args = ['evaluate_search.py', '--candidate', candidate.base]
        if suite:
            args += ['--suite', suite]
        if baseline:
            args += ['--baseline', baseline.base]
        with patch.object(sys, 'argv', args), patch('time.sleep'), redirect_stdout(StringIO()) as stdout, \
                patch.dict(os.environ, XYZ_MCP_TOKEN='xyz-secret', FIRECRAWL_API_KEY='old-secret'):
            self.assertEqual(evaluate_search.main(), code)
        report = stdout.getvalue()
        for text in ('xyz-secret', 'old-secret', 'sensitive text', 'Python tutorial', 'https://'):
            self.assertNotIn(text, report)
        data = json.loads(report)
        decoded = json.dumps(data, ensure_ascii=False)
        self.assertFalse(any(body['query'] in decoded for _, _, body in candidate.calls))
        return data

    def test_candidate_sends_forty_localized_queries_and_counts_url_hits(self):
        def answer(body):
            return results('https://docs.python.org/ja/3/tutorial/index.html',
                           'https://rust-lang.org/ja/',
                           'https://developer.mozilla.org/ja/docs/Web/JavaScript/Guide/Loops_and_iteration',
                           'https://ja.wikipedia.org/wiki/%E6%83%85%E5%A0%B1%E6%A4%9C%E7%B4%A2#history',
                           'https://docs.python.org/3/tutorial/?x')
        server = self.server(answer)
        report = self.evaluate(server)
        self.assertNotIn('baseline', report)
        self.assertEqual(len(server.calls), 40)
        self.assertEqual(len({body['query'] for _, _, body in server.calls}), 40)
        for path, auth, body in server.calls:
            self.assertEqual((path, auth), ('/v2/search', 'Bearer xyz-secret'))
            self.assertEqual(body, dict(query=body['query'], limit=5, mode='local',
                                        lang=body['lang'], country={'ja': 'JP', 'en': 'US'}[body['lang']]))
        for lang, hits in [('ja', 20), ('en', 5)]:
            summary = report['candidate'][lang]
            self.assertEqual((summary['total'], summary['success'], summary['local']), (20, 20, 20))
            self.assertEqual(summary['hits_at_5'], hits)
        self.assertEqual(report['candidate']['en']['ranks'].count(5), 5)

    def test_mixed_suite_requires_both_manuals_in_a_single_unlocalized_response(self):
        def answer(body):
            module = body['query']
            en = f'https://docs.python.org/3/library/{module}.html'
            ja = f'https://docs.python.org/ja/3/library/{module}.html'
            padding = ['https://example.org/other'] * (9 if module == 'asyncio' else 8)
            return results(en, *padding, ja)

        new = self.server(answer)
        report = self.evaluate(new, suite='mixed')['candidate']['mixed']
        self.assertEqual((report['total'], report['success'], report['local']), (10, 10, 10))
        self.assertEqual(report['hits_at_10'], 9)
        self.assertEqual(report['ranks'].count(10), 9)
        self.assertEqual(report['ranks'].count(0), 1)
        self.assertEqual(report['ja_ranks'].count(10), 9)
        self.assertEqual(report['en_ranks'], [1] * 10)
        self.assertEqual(len({body['query'] for _, _, body in new.calls}), 10)
        self.assertEqual(len(new.calls), 10)
        for _, _, body in new.calls:
            self.assertEqual(body, dict(query=body['query'], mode='local', limit=10))

    def test_mixed_suite_can_compare_direct_firecrawl_with_no_credentials(self):
        new = self.server(lambda body: results())
        old = self.server(lambda body: legacy_results('https://docs.python.org/ja/3/library/json.html',
                                                      'https://docs.python.org/3/library/json.html'))
        report = self.evaluate(new, old, code=1, suite='mixed')
        self.assertEqual(report['meets_baseline'], {'mixed': False})
        self.assertEqual(report['baseline']['mixed']['hits_at_10'], 1)
        self.assertTrue(all(auth is None and 'mode' not in body for _, auth, body in old.calls))

    def test_python_suite_scores_only_exact_localized_manual_pages(self):
        new = self.server(lambda body: results('https://docs.python.org/ja/3/library/json.html/other',
                                               'https://docs.python.org/3/library/json.html',
                                               'https://docs.python.org/ja/3/library/json.html#basic-usage',
                                               'https://docs.python.org/3/library/os.html',
                                               'https://docs.python.org/ja/3/library/pathlib.html'))
        report = self.evaluate(new, suite='python')
        self.assertEqual(set(report), {'candidate'})
        self.assertEqual(report['candidate']['ja']['ranks'], [3, 5] + [0] * 18)
        self.assertEqual(report['candidate']['en']['ranks'], [2] + [0] * 18 + [4])
        self.assertEqual(len({body['query'] for _, _, body in new.calls}), 40)
        self.assertEqual([(body['lang'], body['country'], body['mode']) for _, _, body in new.calls],
                         [('ja', 'JP', 'local')] * 20 + [('en', 'US', 'local')] * 20)

    def test_paired_locales_anonymous_baseline_and_top_five_cutoff(self):
        old = self.server(lambda body: legacy_results('https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html',
                                               'https://en.wikipedia.org/wiki/Information_retrieval',
                                               'https://developer.mozilla.org/en-US/docs/Web/JavaScript/Guide',
                                               'https://www.rust-lang.org/ja/'))
        new = self.server(lambda body: results('https://doc.rust-lang.org/bookish',
                                               'https://en.wikipedia.org/wiki/Information_retrieval_system',
                                               'https://developer.mozilla.org.example.org/en-US/docs/Web/JavaScript/Guide',
                                               'https://www.rust-lang.org/ja/',
                                               'https://www.rust-lang.org/ja/',
                                               'https://en.wikipedia.org/wiki/Information_retrieval'))
        report = self.evaluate(new, old, code=1)
        self.assertEqual(len(old.calls), 40)
        for (path, auth, body), (_, _, candidate) in zip(old.calls, new.calls):
            self.assertEqual((path, auth), ('/v2/search', None))
            self.assertNotIn('mode', body)
            self.assertEqual(dict(body, mode='local'), candidate)
        self.assertEqual(report['baseline']['en']['hits_at_5'], 15)
        self.assertEqual(report['candidate']['en']['hits_at_5'], 0)
        self.assertEqual(report['meets_baseline'], dict(ja=True, en=False))

    def test_response_failures_are_separate_from_valid_empty_searches(self):
        invalid = iter([(503, dict(error='sensitive text')),
                        (200, dict(success=False, data=dict(web=[]))),
                        (200, dict(success=True, data=dict(web={}))),
                        (200, dict(success=True, data=dict(web=[dict(url=1)])))])
        old = self.server(lambda body: next(invalid, legacy_results()))
        new = self.server(lambda body: results())
        report = self.evaluate(new, old, code=1)
        self.assertEqual(report['baseline']['ja']['success'], 16)
        self.assertEqual(report['candidate']['ja']['success'], 20)
        self.assertEqual(report['candidate']['ja']['hits_at_5'], 0)
        self.assertEqual(report['meets_baseline'], dict(ja=None, en=True))

    def test_baseline_must_bypass_the_new_gateway(self):
        for suite in (None, 'python', 'mixed'):
            old = self.server(lambda body: results())
            new = self.server(lambda body: results())
            report = self.evaluate(new, old, code=1, suite=suite)
            self.assertIn('baseline', report['aborted'])
            self.assertEqual((len(new.calls), len(old.calls)), (1, 1))

    def test_unconfirmed_local_search_cannot_score(self):
        status, reply = results('https://docs.python.org/ja/3/tutorial/')
        del reply['fallbackUsed']
        new = self.server(lambda body: (status, reply))
        report = self.evaluate(new, code=1)
        ja = report['candidate']['ja']
        self.assertEqual((ja['success'], ja['local'], ja['hits_at_5']), (20, 0, 0))

    def test_firecrawl_omits_web_when_there_are_no_hits(self):
        old = self.server(lambda body: (200, dict(success=True, data={})))
        new = self.server(lambda body: results())
        report = self.evaluate(new, old)
        self.assertEqual(report["baseline"]["en"]["success"], 20)
        self.assertEqual(report["baseline"]["en"]["hits_at_5"], 0)
        report = self.evaluate(old, code=1)
        self.assertEqual(report["candidate"]["en"]["success"], 0)

    def test_explicit_fallback_stops_further_requests(self):
        for suite in (None, 'python', 'mixed'):
            status, reply = results('https://docs.python.org/ja/3/tutorial/')
            reply['fallbackUsed'] = True
            new = self.server(lambda body: (status, reply))
            old = self.server(lambda body: results())
            report = self.evaluate(new, old, code=1, suite=suite)
            self.assertEqual(len(new.calls), 1)
            self.assertFalse(old.calls)
            self.assertTrue(report['aborted'])

    def test_cannot_send_candidate_credentials_to_the_baseline_origin(self):
        server = self.server(lambda body: results())
        with redirect_stderr(StringIO()), self.assertRaises(SystemExit):
            self.evaluate(server, server)
        self.assertFalse(server.calls)


if __name__ == '__main__':
    unittest.main()
