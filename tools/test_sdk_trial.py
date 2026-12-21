"""Limit the SDK comparison to its intended trial servers."""
from argparse import ArgumentTypeError
from os import environ
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace as Record
from unittest import TestCase, main
from unittest.mock import Mock, patch

from compare_sdk_trial import job, local, measure, summary


class TrialTest(TestCase):
    base = 'http://127.0.0.1:5252'
    url = base + '/v2/crawl/test'

    def fake(self, next_url):
        client = Mock()
        client.start_crawl.return_value = Record(id='test', url=self.url)
        client.get_crawl_status.return_value = Record(
            status='completed', completed=2,
            data=[Record(metadata=Record(source_url='a'), markdown='A')], next=next_url)
        client.get_crawl_status_page.return_value = Record(
            data=[Record(metadata=Record(source_url='b'), markdown='B')], next=None)
        return client

    def test_failed_rehearsal_never_echoes_private_paths_or_sdk_payloads(self):
        script = Path(__file__).with_name('exercise_retirement.py')
        with tempfile.TemporaryDirectory() as folder:
            missing = Path(folder) / 'private-fixture'
            run = subprocess.run([sys.executable, script, '--edge', missing, '--binary', missing,
                                  '--index', missing], text=True, capture_output=True, timeout=20)
        self.assertEqual(run.returncode, 1)
        self.assertFalse(run.stdout)
        self.assertRegex(run.stderr, r'^Trial failed FileNotFoundError \[[0-9, ]+\]\n\Z')

    def test_client_never_sends_credentials_to_a_different_service(self):
        for url in ('https://example.org', 'http://127.0.0.1:5/', self.base + '/v2/crawl/other?skip=1'):
            c = self.fake(url)
            with self.assertRaises(ValueError):
                job(c, self.base, 'crawl', {}, 2)
            c.get_crawl_status_page.assert_not_called()
        for url in ('https://example.org/', self.base + '/v2', self.base + '?key=u',
                    'http://127.0.0.1', 'http://u:p@127.0.0.1:81'):
            with patch.dict(environ, XYZ_BASE=url), self.assertRaises((ValueError, ArgumentTypeError)):
                local('XYZ_BASE')

    def test_report_checks_visible_origin_and_page_advance(self):
        checks = {}
        client = self.fake(self.url + '?skip=1')
        self.assertTrue(job(client, self.base, 'crawl', checks, 2))
        self.assertEqual(checks, dict(cursor_pages=1, job_url_matches_entry=True))
        client.start_crawl.return_value.url = 'http://localhost:3002/v2/crawl/test'
        self.assertTrue(job(client, self.base, 'crawl', checks, 2))
        self.assertFalse(checks['job_url_matches_entry'])
        client.get_crawl_status_page.return_value.data = []
        with self.assertRaises(ValueError):
            job(client, self.base, 'crawl', {}, 2)

    def test_latency_excludes_failures_and_output_omits_payloads(self):
        def failed():
            raise RuntimeError('private')
        stats = summary([measure(failed)] + [(n, None) for n in range(1, 21)])
        self.assertEqual((stats['attempts'], stats['successes'], stats['median_ms'], stats['p95_ms']),
                         (21, 20, 10.5, 19))
        self.assertNotIn('private', str(stats))


if __name__ == '__main__':
    main()
