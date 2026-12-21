"""Exercise the comparison CLI against two isolated HTTP servers."""
import json
import os
from pathlib import Path
import subprocess
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread
import unittest
from unittest.mock import patch


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.reply(request)

    def do_GET(self):
        self.reply(None)

    def reply(self, request):
        auth = self.headers.get('Authorization')
        self.server.calls.append((self.path, auth))
        status, result = self.server.answer(self.path, request, auth)
        self.send_response(status)
        if hasattr(self.server, 'backend'):
            self.send_header('X-XYZSearch-Backend', self.server.backend)
        if status == 302:
            self.send_header('Location', self.server.redirect)
        self.end_headers()
        self.wfile.write(json.dumps(result).encode())


def answer(path, request, auth):
    if path == '/v2/search':
        reply = dict(success=True, data=dict(web=[
            dict(url='https://docs.python.org/3/tutorial/'), dict(url='https://example.org/')]))
        if 'mode' in request:
            reply['fallbackUsed'] = False
        return 200, reply
    if path == '/v2/map':
        return 200, dict(success=True, links=[dict(url='https://books.toscrape.com/abc')])
    if path in ('/v1/scrape', '/v2/scrape'):
        return 200, dict(success=True, data=dict(
            metadata=dict(url=request['url'], statusCode=200, contentType='text/html', scrapeId='private-id'),
            markdown='For use in documentation examples. private-text', links=['https://example.org/'],
            rawHtml='<small itemprop="author" class="author test"> Albert\n Einstein </small>'))
    return 500, dict(error='private-text')


class Comparison(unittest.TestCase):
    def server(self, responder):
        server = HTTPServer(('127.0.0.1', 0), Handler)
        server.calls = []
        server.answer = responder
        server.base = f'http://127.0.0.1:{server.server_port}'
        self.addCleanup(server.server_close)
        thread = Thread(target=server.serve_forever, args=(.01,))
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        return server

    def setUp(self):
        self.old = self.server(answer)
        self.new = self.server(lambda p, r, a: answer(p, r, a) if a else (401, dict(success=False)))
        self.new.redirect = self.old.base + '/leak'

    def compare(self, *flags, code=0):
        result = subprocess.run([sys.executable, Path(__file__).with_name('compare_firecrawl.py'),
                                 '--baseline', self.old.base, '--candidate', self.new.base, *flags],
                                env=dict(os.environ, XYZ_MCP_TOKEN='secret-new', FIRECRAWL_API_KEY='secret-old'),
                                capture_output=True, text=True, timeout=8)
        self.assertEqual(result.returncode, code, result.stderr + result.stdout)
        for word in ('secret-new', 'secret-old', 'private-id', 'private-text', 'Python tutorial'):
            self.assertNotIn(word, result.stdout + result.stderr)
        return json.loads(result.stdout)

    def test_baseline_must_not_compare_xyzsearch_to_itself(self):
        self.old.answer = lambda p, r, a: answer(p, dict(r, mode='local') if p == '/v2/search' else r, a)
        report = self.compare(code=1)
        self.assertFalse(report['baseline']['search']['passed'])

    def test_cutover_probe_stops_before_sending_options_to_an_unguarded_origin(self):
        result = subprocess.run([sys.executable, Path(__file__).with_name('check_cutover.py'),
                                 '--origin', self.old.base, '--stage', 'legacy'],
                                env=dict(os.environ, XYZ_MCP_TOKEN='unrelated', FIRECRAWL_API_KEY='unrelated'),
                                capture_output=True, text=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.old.calls, [('/v2/search', None)])
        self.assertIn('expected firecrawl HTTP 200', result.stderr)
        self.assertNotIn('unrelated', result.stderr + result.stdout)

    def test_live_timings_require_distinct_routes_and_visible_text(self):
        import check_cutover
        from compare_firecrawl import origin

        def sample(path, body, auth):
            self.assertIsNone(auth)
            self.assertEqual(body['maxAge'], 0)
            self.assertFalse(body['storeInCache'])
            status, reply = answer(path, body, auth)
            reply['data']['markdown'] = 'Albert Einstein'
            return status, reply

        self.old.answer = self.new.answer = sample
        self.new.backend = 'xyzsearch'
        args = origin(self.old.base), origin(self.new.base)
        with patch('time.sleep'), patch('builtins.print'):
            report = check_cutover.compare_scrapes(*args)
            for page in ('static', 'js'):
                for name in ('firecrawl', 'xyzsearch'):
                    self.assertEqual(len(report[page][name]), 3)
            self.old.backend = 'xyzsearch'
            with self.assertRaises(ValueError):
                check_cutover.compare_scrapes(*args)
            del self.old.backend
            self.old.answer = answer
            with self.assertRaises(ValueError):
                check_cutover.compare_scrapes(*args)

    def test_separate_credentials_and_no_jobs_by_default(self):
        report = self.compare()
        self.assertTrue(report['passed'])
        self.assertEqual(report['candidate']['anonymous']['status'], 401)
        for server, key in ((self.old, 'secret-old'), (self.new, 'secret-new')):
            self.assertEqual({auth for _, auth in server.calls}, {None, 'Bearer ' + key})
            self.assertEqual(len(server.calls), 7)
            self.assertNotIn('/v2/crawl', dict(server.calls))
            self.assertNotIn('/v2/batch/scrape', dict(server.calls))

    def test_jobs_submitted_once_and_get_bound_to_origin(self):
        def jobs(path, request, auth):
            if path in ('/v2/crawl', '/v2/batch/scrape'):
                return 200, dict(success=True, id='job-1', url=self.new.redirect)
            if path.endswith('/job-1'):
                return 200, dict(success=True, status='completed', completed=1, total=1,
                                 data=[dict(markdown='This domain is for use in documentation examples.')])
            return answer(path, request, auth)

        self.old.answer = jobs
        self.new.answer = lambda p, r, a: jobs(p, r, a) if a else (401, {})
        report = self.compare('--jobs', code=1)
        self.assertFalse(report['candidate']['batch']['url_matches'])
        self.assertTrue(report['candidate']['batch']['completed'])
        self.assertFalse(report['candidate']['batch']['passed'])
        for server, key in ((self.old, 'secret-old'), (self.new, 'secret-new')):
            for path in ('/v2/crawl', '/v2/batch/scrape'):
                self.assertEqual(server.calls.count((path, 'Bearer ' + key)), 1)
                self.assertIn((path + '/job-1', 'Bearer ' + key), server.calls)
            self.assertNotIn('/leak', dict(server.calls))

    def test_matching_status_links_and_content_pass(self):
        timing = dict(createdAt='2026-12-21T00:00:00.850Z', completedAt='2026-12-21T00:00:01.100Z',
                      duration=0.25)

        def service(server):
            def reply(path, request, auth):
                if server is self.new and not auth:
                    return 401, {}
                if path in ('/v2/crawl', '/v2/batch/scrape'):
                    return 200, dict(success=True, id='job', url=server.base + path + '/job')
                if path.endswith('/job'):
                    return 200, dict(success=True, status='completed', completed=1, total=1,
                                     data=[dict(markdown='documentation examples')], **timing)
                return answer(path, request, auth)
            return reply

        self.old.answer = service(self.old)
        self.new.answer = service(self.new)
        self.assertTrue(self.compare('--jobs')['passed'])
        for duration in (250, True, None):
            timing['duration'] = duration
            report = self.compare('--jobs', code=1)
            for job in ('crawl', 'batch'):
                self.assertTrue(report['candidate'][job]['completed'])
                self.assertFalse(report['candidate'][job]['timing_fields'])
                self.assertFalse(report['candidate'][job]['passed'])

    def test_job_times_need_real_timezone_aware_timestamps(self):
        from compare_firecrawl import valid_job_timing

        job = dict(createdAt='2026-12-21T00:00:00.000Z', completedAt='2026-12-21T09:00:00.250+09:00',
                   duration=0.25)
        self.assertTrue(valid_job_timing(job))
        for change in (dict(createdAt=None), dict(createdAt='2026-12-21T00:00:00'),
                       dict(completedAt='missing'), dict(completedAt='2026-12-20T23:59:59Z'),
                       dict(duration=-1)):
            self.assertFalse(valid_job_timing({**job, **change}))

    def test_static_script_is_not_rendered_text_and_empty_map_is_regression(self):
        def incomplete(path, request, auth):
            if path == '/v2/map':
                return 200, dict(success=True, links=[], warning='No results')
            status, result = answer(path, request, auth)
            if path == '/v2/scrape':
                result['data']['rawHtml'] = '<script>const x = \'<small class="author">Albert Einstein</small>\';</script>'
            return status, result

        self.old.answer = lambda p, r, a: incomplete(p, r, a) if p == '/v2/map' else answer(p, r, a)
        self.new.answer = lambda p, r, a: incomplete(p, r, a) if a else (401, {})
        report = self.compare(code=1)
        self.assertFalse(report['candidate']['render']['passed'])
        self.assertFalse(report['candidate']['map']['passed'])
        self.assertTrue(report['baseline']['map']['passed'])

    def test_redirect_missing_metadata_and_bad_id_fail_closed(self):
        def broken(path, request, auth):
            if not auth:
                return 401, {}
            if path == '/v1/scrape':
                return 302, {}
            if path == '/v2/scrape':
                return 200, dict(success=True, data=dict(markdown='documentation examples', links=[]))
            if path in ('/v2/crawl', '/v2/batch/scrape'):
                return 200, dict(success=True, id='../escape')
            return answer(path, request, auth)

        self.new.answer = broken
        report = self.compare('--jobs', code=1)
        self.assertFalse(report['passed'])
        for case in ('v1', 'scrape', 'crawl', 'batch'):
            self.assertFalse(report['candidate'][case]['passed'])
        self.assertEqual(report['candidate']['v1']['status'], 302)
        self.assertNotIn('/leak', dict(self.old.calls))
        self.assertEqual(len(self.new.calls), 9)


if __name__ == '__main__':
    unittest.main()
