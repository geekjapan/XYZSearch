"""Exercise HTTP validators, robots, cache integrity and holdoff without networking."""
import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch

if __package__:
    from . import python_archives as docs
else:
    import python_archives as docs


class Archives(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cache = Path(tmp.name)
        self.calls = []
        self.status = 200
        self.rules = b'User-agent: *\nDisallow: /release\n'
        for target, fake in [('request', self.request), ('pause', lambda seconds: None)]:
            mock = patch.object(docs, target, fake)
            mock.start()
            self.addCleanup(mock.stop)

    def request(self, path, headers):
        self.calls.append((path, headers))
        if path == '/robots.txt':
            return 200, {}, self.rules
        if self.status == 304 and not headers:
            return 200, {}, b'new'
        if self.status == 'timeout':
            raise TimeoutError()
        return self.status, {'etag': '"v1"', 'last-modified': 'Thu, 17 Dec 2026 08:12:54 GMT',
                             'retry-after': '600'}, b'document' if self.status == 200 else b''

    def fetch(self):
        return docs.fetch_pair(self.cache, '3.15')

    def test_304_requires_intact_cache_and_uses_both_validators(self):
        paths, downloaded = self.fetch()
        self.assertEqual(downloaded, 16)
        self.status = 304
        self.assertEqual(self.fetch()[1], 0)
        self.assertEqual(self.calls[-1][1], {'If-None-Match': '"v1"',
                                             'If-Modified-Since': 'Thu, 17 Dec 2026 08:12:54 GMT'})
        paths['ja'].write_bytes(b'tampered')
        self.assertEqual(self.fetch()[1], 3)
        self.assertFalse(self.calls[-1][1])
        self.assertEqual(paths['ja'].read_bytes(), b'new')

    def test_robots_prevents_both_requests_before_download(self):
        self.rules = b'User-agent: *\nDisallow: /ja/\n'
        with self.assertRaises(ValueError):
            self.fetch()
        self.assertEqual(len(self.calls), 1)

    def test_wildcard_block_on_translation_stops_both_archives(self):
        self.rules = b'User-agent: *\nDisallow: /ja/*/archives/*.zip$\n'
        with self.assertRaises(ValueError):
            self.fetch()
        self.assertEqual(self.calls, [('/robots.txt', {})])

    def test_selected_group_sets_full_request_interval(self):
        for directive, delay in [(b'Crawl-delay: 2.75', 2.75), (b'Request-rate: 2 / 13', 13)]:
            self.rules = (b'User-agent: *\nDisallow: /\nCrawl-delay: 20\n'
                          b'User-agent: xyzsearch\nAllow: /\n' + directive)
            with self.subTest(directive=directive), patch.object(docs, 'pause') as pause:
                self.assertEqual(self.fetch()[1], 16)
                self.assertEqual([call.args[0] for call in pause.call_args_list], [delay, delay])

    def test_missing_robots_is_distinct_from_empty_or_partial_success(self):
        for fields, content in [({}, b''), ({}, b'Sign in to continue'),
                                ({'content-range': 'bytes 0-12/40'}, b'User-agent: *')]:
            with self.subTest(fields=fields, content=content), patch.object(
                    docs, 'request', return_value=(200, fields, content)) as request:
                with self.assertRaises(ValueError):
                    self.fetch()
                request.assert_called_once_with('/robots.txt', {})
            (self.cache / 'retry-at').unlink(missing_ok=True)
        with patch.object(docs, 'request', side_effect=[(404, {}, b''), (200, {}, b'en'), (200, {}, b'ja')]):
            self.assertEqual(self.fetch()[1], 4)

    def test_retry_is_relative_to_receipt_and_challenges_never_allow_a_download(self):
        for status in (429, 503):
            now = [100.0]
            def delayed(path, headers):
                now[0] += 15.25
                return status, {'retry-after': '600', 'cf-mitigated': 'challenge'}, b''
            with patch.object(docs, 'time', lambda: now[0]), patch.object(docs, 'request', delayed):
                with self.assertRaises(ValueError):
                    docs.checked_request(self.cache, '/robots.txt', {})
                self.assertGreaterEqual(int((self.cache / 'retry-at').read_text()), now[0] + 600)
        for fields, content in [({'cf-mitigated': 'challenge'}, b'wait'),
                                ({'cf-mitigated': 'other, Challenge'}, b'User-agent: *'),
                                ({}, b'<!doctype html><title>Sign in</title>')]:
            (self.cache / 'retry-at').unlink(missing_ok=True)
            with patch.object(docs, 'request', return_value=(200, fields, content)) as request:
                with self.assertRaises(ValueError):
                    self.fetch()
                self.assertEqual(request.call_count, 1)

    def test_failure_does_not_replace_content_or_allow_immediate_retries(self):
        for status in [429, 503, 'timeout']:
            with self.subTest(status=status), tempfile.TemporaryDirectory() as directory:
                self.cache = Path(directory)
                self.status = 200
                paths, _ = self.fetch()
                self.status = status
                with self.assertRaises((ValueError, OSError)):
                    self.fetch()
                before = len(self.calls)
                with self.assertRaises(ValueError):
                    self.fetch()
                self.assertEqual(before, len(self.calls))
                self.assertEqual(paths['en'].read_bytes(), b'document')


if __name__ == '__main__':
    unittest.main()
