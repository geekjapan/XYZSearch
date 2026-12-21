"""Offline checks of the retirement report. All operations use synthetic data."""
import json
import unittest

from retirement import report, utc

DAY = 86400
T = 1700000000
END = T + 7*DAY
OK = 'backend=xyzsearch route=search status=200 ms=14 reason=native'
CLEAR = dict(
    first_utc=utc(T), last_utc=utc(END),
    longest_cycle_seconds=DAY, cycle_observed=True, coverage_verified=True,
    clients_verified=True, authority_verified=True, required_scenarios_passed=True,
    external_fallback_verified=True, local_standby_verified=True, results_collected=True,
    pending_jobs=0, live_sessions=0, outstanding_results=0, required_gaps=0,
    legacy_attempts_under_isolation=0, duplicate_submissions=0, credential_leaks=0, rollback_seconds=88,
)


def event(message, t=T):
    return json.dumps({'MESSAGE': message, '__REALTIME_TIMESTAMP': str(t * 1000000),
                       'other': 'private-fixture'})


def series(days=7):
    return [event(OK, T+i*DAY) for i in range(days+1)]


class RetirementTests(unittest.TestCase):
    def test_dashboard_retains_seven_utc_days_of_counts_only(self):
        from retirement import dashboard
        rows = series() + [
            event('backend=firecrawl route=search status=503 ms=1', END),
            event('backend=standby route=search status=200 ms=2 reason=primary_unreachable', END),
            event('backend=none route=search status=409 ms=1 reason=blocked', END),
            event('private-fixture', END),
        ]
        result = dashboard(rows, now=END)
        self.assertEqual(len(result['days']), 7)
        self.assertEqual(result['first'], T + DAY)
        self.assertEqual(result['last'], END)
        self.assertEqual(result['unclassified'], 1)
        self.assertEqual(result['days'][-1], dict(day=END // DAY * DAY, requests=4,
                         firecrawl=1, standby=1, blocked=1, missing_reason=1))
        self.assertNotIn('private-fixture', json.dumps(result))
        self.assertNotIn('MESSAGE', json.dumps(result))
        self.assertLess(len(json.dumps(result)), 4096)
        self.assertEqual(dashboard([], now=END)['days'], [])

    def test_unknown_and_short_period_never_clear(self):
        for days, checks in [(7,None), (6,CLEAR), (7,dict(CLEAR, longest_cycle_seconds=8*DAY)),
                             (7,dict(CLEAR,cycle_observed=False)), (7,dict(CLEAR,rollback_seconds=301)),
                             (7,dict(CLEAR,outstanding_results=1)), (7,dict(CLEAR,pending_jobs=False)),
                             (7,dict(CLEAR,clients_verified='yes'))]:
            self.assertFalse(report(series(days), checks, now=END)['eligible'])
        self.assertFalse(report(series(), CLEAR)['eligible'])
        self.assertTrue(report(series(), CLEAR, now=END)['eligible'])
        self.assertFalse(report(series(), dict(CLEAR,first_utc=utc(T+1)), now=END)['eligible'])
        self.assertFalse(report([series()[0],series()[-1]], CLEAR)['eligible'])

    def test_each_handoff_attempt_counts_and_reasons_are_separate(self):
        rows = series() + [
            event('backend=firecrawl route=crawl status=200 ms=700 reason=legacy_only'),
            event('backend=firecrawl route=search status=422 ms=2 reason=unknown_field'),
            event('backend=firecrawl route=search status=502 ms=300 reason=not_ready'),
            event('backend=none route=batch status=409 ms=0 reason=legacy_only'),
            event('backend=standby route=search status=200 ms=12 reason=primary_unreachable')]
        data = report(rows, CLEAR)
        self.assertFalse(data['eligible'])
        self.assertEqual(data['requests'], 13)
        self.assertEqual(data['old_dispatches'], 3)
        self.assertEqual(data['blocked_handoffs'], 1)
        self.assertEqual(data['standby'], 1)
        self.assertEqual(data['old_by_cause'], {'unsupported':2,'outage':1})
        self.assertNotIn('private', json.dumps(data))
        failures = [r for r in data['buckets'] if r['failures']]
        self.assertEqual(sum(r['failures'] for r in failures), 3)
        self.assertEqual(sum(r['ms_sum'] for r in failures), 302)
        self.assertFalse(report(series()+[rows[-2]], CLEAR)['eligible'])

    def test_historical_dispatches_are_counted_but_their_cause_is_unknown(self):
        old = 'backend=firecrawl route=search status=200 ms=12'
        data = report(series() + [event(old)], CLEAR)
        self.assertEqual(data['old_dispatches'], 1)
        self.assertEqual(data['old_by_cause'], {'unknown':1})
        self.assertEqual(data['missing_reason'], 1)
        refused = report([event(old.replace('firecrawl', 'none'))])
        self.assertEqual(refused['blocked_handoffs'], 0)
        self.assertEqual(refused['missing_reason'], 1)
        self.assertEqual(data['unclassified'], 0)
        self.assertFalse(data['eligible'])

    def test_no_free_text_and_never_treat_unknown_as_zero(self):
        cases = [event(OK+' private-fixture'),event(OK.replace('search','private-fixture')),
                 event(OK.replace('native','private-fixture')),event(OK.replace('xyzsearch','private')),
                 event(OK,4102444800),'{', '[]',event(OK.replace('200', '0'))]
        result = report(cases+series(), CLEAR)
        self.assertEqual(result['unclassified'], len(cases))
        self.assertFalse(result['eligible'])
        self.assertNotIn('private',json.dumps(result))
        # Historical records lacked operation names for the stateful endpoints.
        self.assertFalse(report(series()+[event(OK.replace('search','other'))], CLEAR)['eligible'])


if __name__ == '__main__':
    unittest.main()
