"""Check the paired route measurement contract."""
import unittest
from measure_routes import summarize


class Report(unittest.TestCase):
    def test_keeps_samples_and_policy_calls_separate(self):
        raw = '\n'.join(f'matrix rest {i} {i} 2 1' for i in range(20, 0, -1))
        got = summarize(raw, {'rest'}, 20)['rest']
        self.assertEqual(got, dict(samples=20, p50_us=10, p95_us=19,
                                   document_gets=40, policy_gets=20))

    def test_refuses_missing_repeated_or_excess_fetches(self):
        line = 'matrix rest 1 300 2 1\n'
        for raw in ['', line, line*2, line+'matrix rest 2 309 3 1', line+'matrix mcp 2 100 2 0']:
            with self.assertRaises(ValueError):
                summarize(raw, {'rest'}, 2)


if __name__ == '__main__':
    unittest.main()
