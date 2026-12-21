"""A transport or permission failure is never a faster observation."""
import unittest

from measure_latency import check_search, check_scrape, distribution, alternating, compatible


class Latency(unittest.TestCase):
    def test_compatible_keeps_the_same_order_and_questions(self):
        self.assertEqual(list(alternating(2)), [(1, 'fresh'), (1, 'reuse'), (2, 'reuse'), (2, 'fresh')])
        self.assertEqual(distribution([1, 4, 6, 9]), dict(count=4, median=5.0, p95=9, minimum=1, maximum=9))
        compatible([['a'], ['b']], [['a'], ['b']])
        with self.assertRaises(ValueError):
            compatible([['a'], ['b']], [['b'], ['a']])

    def test_empty_external_or_incomplete_fails(self):
        url = 'https://example.com/'
        data = dict(success=True, fallbackUsed=False, data={'web': [{'url': url}]})
        self.assertEqual(check_search(data, 1), [url])
        for row in [{}, {**data, 'data': {}}, {**data, 'fallbackUsed': True},
                    {**data, 'data': {'web': []}}, {**data, 'data': {'web': [{'url': 'bad'}]}}]:
            with self.assertRaises(ValueError):
                check_search(row, 1)
        for markdown in ['', '半分', 'untrusted text only']:
            with self.assertRaises(ValueError):
                check_scrape(dict(success=True, data={'markdown': markdown}), 'browser')
