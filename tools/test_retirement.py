"""Offline checks of the retirement report. All operations use synthetic data."""
import json
from itertools import product
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

from retirement import LEGACY_ONLY_OPERATIONS, dashboard, parse_operation, report, utc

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
    def test_rehearsal_requires_a_classified_operation_and_reason(self):
        self.assertEqual(parse_operation('2026/12/21 00:00:00 ' + OK),
                         ('xyzsearch', 'search', 200, 14, 'native'))
        for bad in [OK.split(' reason=')[0], OK.replace('native', 'blocked'),
                    OK.replace('route=search', 'route=other'),
                    'backend=firecrawl route=search status=200 ms=1 reason=native',
                    'backend=xyzsearch route=mcp status=200 ms=1 reason=translated',
                    'backend=none route=mcp status=200 ms=1 reason=blocked']:
            with self.subTest(message=bad), self.assertRaises(ValueError):
                parse_operation(bad)

    def test_legacy_only_operations_remain_dependencies(self):
        fixture = Path(__file__).resolve().parents[1] / "deploy/cutover/testdata/legacy-operations.tsv"
        operations = [line.split()[2] for line in fixture.read_text().splitlines()]
        # Gateways installed before December 23, 2026 forwarded GET / as well.
        operations.append('root')
        self.assertCountEqual(operations, LEGACY_ONLY_OPERATIONS)
        for op in operations:
            for backend, status in [('firecrawl', 200), ('none', 409)]:
                with self.subTest(op=op, backend=backend):
                    message = f'backend={backend} route={op} status={status} ms=1 reason=legacy_only'
                    self.assertEqual(parse_operation(message), (backend, op, status, 1, 'legacy_only'))
                    data = report(series() + [event(message)], CLEAR, now=END)
                    self.assertEqual(data['blockers'], ['legacy_dependency_or_cycle'])
                    self.assertEqual(data['old_dispatches'], int(backend == 'firecrawl'))
                    self.assertEqual(data['blocked_handoffs'], int(backend == 'none'))
                    self.assertFalse(data['eligible'])
            with self.subTest(op=op), self.assertRaises(ValueError):
                parse_operation(OK.replace('route=search', f'route={op}'))

    def test_root_answered_by_the_gateway_is_not_a_dependency(self):
        message = 'backend=edge route=root status=200 ms=0 reason=static'
        self.assertEqual(parse_operation(message), ('edge', 'root', 200, 0, 'static'))
        rows = series() + [event(message, END)]
        data = report(rows, CLEAR, now=END)
        self.assertTrue(data['eligible'])
        self.assertEqual((data['old_dispatches'], data['blocked_handoffs']), (0, 0))
        self.assertEqual(dashboard(rows, now=END)['days'][-1]['firecrawl'], 0)
        for old, new in [('root', 'search'), ('root', 'other'), ('200', '502'), (' reason=static', ''),
                         ('static', 'legacy_only'), ('edge', 'firecrawl'), ('edge', 'none')]:
            bad = message.replace(old, new)
            with self.subTest(message=bad):
                self.assertFalse(report(series() + [event(bad)], CLEAR, now=END)['eligible'])

    def test_legacy_labels_cannot_clear_an_unsupported_request(self):
        for message in [
            'backend=xyzsearch route=agent_status status=404 ms=1 reason=native',
            'backend=firecrawl route=crawl_active status=200 ms=1 reason=noncanonical',
            'backend=none route=browser_list status=422 ms=1 reason=blocked',
            'backend=none route=agent_cancel status=422 ms=1 reason=legacy_only',
            'backend=firecrawl route=agent_status status=200 ms=1',
            'backend=firecrawl route=agent_get status=200 ms=1 reason=legacy_only',
        ]:
            with self.subTest(message=message):
                data = report(series() + [event(message)], CLEAR, now=END)
                self.assertEqual(data['unclassified'], 1)
                self.assertFalse(data['eligible'])
        historical = 'backend=firecrawl route=other status=200 ms=1 reason=legacy_only'
        data = report(series() + [event(historical)], CLEAR, now=END)
        self.assertEqual(data['unknown_operation'], 1)
        self.assertEqual(data['old_dispatches'], 1)
        self.assertFalse(data['eligible'])

    def test_dashboard_retains_seven_utc_days_of_counts_only(self):
        rows = series() + [
            event('backend=firecrawl route=search status=503 ms=1', END),
            event('backend=standby route=search status=200 ms=2 reason=primary_unreachable', END),
            event('backend=none route=search status=403 ms=1 reason=blocked', END),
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
        data = report(series() + [event(old)], CLEAR, now=END)
        self.assertEqual(data['old_dispatches'], 1)
        self.assertEqual(data['old_by_cause'], {'unknown':1})
        self.assertEqual(data['missing_reason'], 1)
        refused = report([event(old.replace('firecrawl', 'none'))])
        self.assertEqual(refused['blocked_handoffs'], 0)
        self.assertEqual(refused['missing_reason'], 1)
        self.assertEqual(data['unclassified'], 0)
        self.assertFalse(data['eligible'])

    def test_reasons_must_match_the_destination(self):
        valid = series() + [
            event(OK.replace('native', 'translated')),
            event('backend=standby route=search status=200 ms=4 reason=primary_unreachable'),
            event('backend=none route=search status=422 ms=0 reason=blocked')]
        self.assertTrue(report(valid, CLEAR, now=END)['eligible'])
        for backend, reason in [('xyzsearch', 'cycle'), ('xyzsearch', 'not_ready'),
                                ('xyzsearch', 'legacy_only'), ('xyzsearch', 'unverified_identity'),
                                ('xyzsearch', 'primary_unreachable'), ('standby', 'native'),
                                ('standby', 'blocked'), ('none', 'translated'),
                                ('none', ''), ('xyzsearch', 'v2_unknown'), ('standby', 'LEGACY_ONLY')]:
            with self.subTest(backend=backend, reason=reason):
                bad = event(OK.replace('xyzsearch', backend).replace('native', reason))
                data = report(valid + [bad], CLEAR, now=END)
                self.assertFalse(data['eligible'])
                self.assertEqual(data['unclassified'], 1)
                self.assertEqual(data['blocked_handoffs'], 0)
                self.assertIsNone(data['observation']['not_before_utc'])
        cycle = event('backend=none route=search status=508 ms=0 reason=cycle')
        data = report(valid + [cycle], CLEAR, now=END)
        self.assertFalse(data['eligible'])
        self.assertEqual(data['blocked_handoffs'], 1)
        self.assertEqual(data['unclassified'], 0)

    def test_operation_and_status_must_match_the_reason(self):
        valid = series() + [event(OK.replace('route=search', 'route=batch'))]
        for op in ('search', 'map', 'scrape', 'scrape_v1'):
            valid.append(event(f'backend=xyzsearch route={op} status=200 ms=1 reason=translated'))
        denial = 'backend=none route=search status={} ms=4 reason=blocked'
        valid.extend(event(denial.format(code)) for code in (400, 403, 413, 415, 422))
        accepted = report(valid, CLEAR, now=END)
        self.assertTrue(accepted['eligible'])
        self.assertEqual(accepted['requests'], len(valid))
        invalid = ['backend=standby route=crawl status=200 ms=1 reason=primary_unreachable',
                   'backend=xyzsearch route=batch status=200 ms=1 reason=translated']
        invalid.extend(denial.format(code) for code in (100, 200, 299, 302, 404, 409, 503, 505, 508))
        for message in invalid:
            with self.subTest(message=message):
                data = report(valid + [event(message)], CLEAR, now=END)
                self.assertFalse(data['eligible'])
                self.assertEqual(data['unclassified'], 1)
                self.assertIsNone(data['observation']['not_before_utc'])
                historical = report(series() + [event(message.split(' reason=')[0])], CLEAR, now=END)
                self.assertFalse(historical['eligible'])
                self.assertEqual(historical['missing_reason'], 1)
                self.assertEqual(historical['unclassified'], 0)

    def test_unrecognized_native_operation_cannot_hide_behind_a_successful_window(self):
        self.assertTrue(report(series(), CLEAR, now=END)['eligible'])
        for status in (200, 404, 405):
            with self.subTest(status=status):
                row = event(f'backend=xyzsearch route=other status={status} ms=1 reason=native', END)
                data = report(series() + [row], CLEAR, now=END)
                self.assertFalse(data['eligible'])
                self.assertEqual(data['unknown_operation'], 1)
                self.assertEqual(data['observation']['last_disqualifying_utc'], utc(END))

    def test_dashboard_counts_old_operations_without_exporting_their_names(self):
        rows = [
            event('backend=firecrawl route=crawl_active status=200 ms=1 reason=legacy_only', END),
            event('backend=none route=agent_status status=409 ms=1 reason=legacy_only', END),
        ]
        view = dashboard(rows, now=END)
        self.assertEqual(view['unclassified'], 0)
        self.assertEqual(view['days'], [dict(day=END // DAY * DAY, requests=2, firecrawl=1,
                                             standby=0, blocked=1, missing_reason=0)])
        self.assertNotIn('agent_status', json.dumps(view))
        self.assertNotIn('crawl_active', json.dumps(view))

    def test_denied_handoffs_require_the_gateway_status(self):
        for reason, status in [('cycle', 508), ('legacy_only', 409), ('unverified_identity', 403),
                               ('rollout_stage', 503), ('not_ready', 503), ('noncanonical', 422),
                               ('content', 422), ('unknown_field', 422), ('unsupported_value', 422),
                               ('unsupported_locale', 422), ('source_combination', 422)]:
            with self.subTest(reason=reason):
                denial = 'backend=none route=search status={} ms=1 reason=' + reason
                valid = report([event(denial.format(status))], now=END)
                self.assertEqual(valid['blocked_handoffs'], 1)
                self.assertEqual(valid['unclassified'], 0)
                bad = [event(denial.format(code), END)
                       for code in (200, 403, 409, 422, 503, 508) if code != status]
                data = report(series() + bad, CLEAR, now=END)
                self.assertEqual(data['unclassified'], len(bad))
                self.assertEqual(data['blocked_handoffs'], 0)
                self.assertEqual(data['requests'], len(series()))
                self.assertFalse(data['eligible'])
                self.assertIsNone(data['observation']['not_before_utc'])
                self.assertEqual(dashboard(bad, now=END)['days'], [])

    def test_invalid_reason_keeps_the_legacy_dispatch_without_attributing_it(self):
        stamp = END - DAY
        invalid = ('native', 'v2_unknown', 'legacy-only', 'LEGACY_ONLY', '', 'private-fixture')
        for op, reason in product(('search', 'agent_status', 'crawl_active'), invalid):
            with self.subTest(op=op, reason=reason):
                line = f'backend=firecrawl route={op} status=200 ms=4 reason={reason}'
                with self.assertRaises(ValueError):
                    parse_operation(line)
                bad = event(line, stamp)
                data = report(series() + [bad], CLEAR, now=END)
                self.assertEqual(data['old_dispatches'], 1)
                self.assertEqual(data['old_by_cause'], {'unknown': 1})
                reasons = [r['reason'] for r in data['buckets'] if r['backend'] == 'firecrawl']
                self.assertEqual(reasons, ['invalid'])
                progress = data['observation']
                self.assertEqual(progress['last_legacy_utc'], utc(stamp))
                self.assertEqual(progress['last_disqualifying_utc'], utc(stamp))
                self.assertIsNone(progress['not_before_utc'])
                self.assertEqual(data['missing_reason'], 0)
                self.assertEqual(data['unclassified'], 1)
                self.assertFalse(data['eligible'])
                export = dashboard([bad, '{}'], now=END)
                self.assertEqual(export['unclassified'], 1)
                self.assertEqual(export['days'], [dict(day=stamp // DAY * DAY, requests=1,
                                 firecrawl=1, standby=0, blocked=0, missing_reason=0)])
                self.assertNotIn('private-fixture', json.dumps([data, export]))

    def test_malformed_legacy_messages_are_excluded(self):
        prefix = 'backend=firecrawl route=search status=200 ms=4 reason='
        rows = [event(prefix + value, END) for value in (
            'legacy_only reason=not_ready', 'private-fixture backend=none',
            'reason=legacy_only', 'private fixture', 'legacy_only\n', 'bad\x00token')]
        data = report(series() + rows, CLEAR, now=END)
        self.assertFalse(data['eligible'])
        self.assertEqual(data['unclassified'], len(rows))
        self.assertEqual(data['old_dispatches'], 0)
        self.assertIsNone(data['observation']['last_legacy_utc'])
        self.assertIsNone(data['observation']['not_before_utc'])
        self.assertEqual(dashboard(rows, now=END)['days'], [])
        self.assertNotIn('private-fixture', json.dumps(data))

    def test_ambiguous_journal_records_cannot_hide_a_handoff(self):
        legacy = 'backend=firecrawl route=search status=200 ms=4 reason=legacy_only'
        for field in [r'"\u004dESSAGE":' + json.dumps(legacy), '"__REALTIME_TIMESTAMP":"0"',
                      '"extra":{"private-fixture":1,"private-fixture":2}', '"extra":NaN']:
            row = '{' + field + ',' + event(OK)[1:]
            data = report(series() + [row], CLEAR, now=END)
            self.assertFalse(data['eligible'])
            self.assertEqual(data['requests'], len(series()))
            self.assertEqual(data['unclassified'], 1)
            self.assertIsNone(data['observation']['not_before_utc'])
            self.assertNotIn('private-fixture', json.dumps(data))

    def test_cli_rejects_ambiguous_attestations_without_echoing_input(self):
        end = int(time.time()) - 1
        start = end - 7*DAY
        rows = '\n'.join(event(OK, start+i*DAY) for i in range(8))
        checks = json.dumps(dict(CLEAR, first_utc=utc(start), last_utc=utc(end)))
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'checks.json'
            cmd = [sys.executable, Path(__file__).with_name('retirement.py'),
                   '--checks', path, '--require-eligible']
            path.write_text(checks)
            result = subprocess.run(cmd, input=rows, text=True, capture_output=True)
            self.assertEqual(result.returncode, 0)
            self.assertTrue(json.loads(result.stdout)['eligible'])
            for field in [r'"\u0070ending_jobs":1', '"clients_verified":false',
                          '"private-fixture":0,"private-fixture":1', '"private-fixture":Infinity']:
                path.write_text('{' + field + ',' + checks[1:])
                result = subprocess.run(cmd, input=rows, text=True, capture_output=True)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(result.stdout, '')
                self.assertIn('cannot read attestation', result.stderr)
                self.assertNotIn('private-fixture', result.stderr)

    def test_last_handoff_restarts_the_lower_bound_even_in_an_unordered_journal(self):
        legacy = 'backend=firecrawl route=search status=200 ms=3 reason=unknown_field'
        blocked = 'backend=none route=batch status=409 ms=0 reason=legacy_only'
        rows = series() + [event(legacy, END-4), event(blocked, END-1), event(legacy, T)]
        data = report(reversed(rows), CLEAR, now=END)
        progress = data['observation']
        self.assertEqual(progress['last_legacy_utc'], utc(END-4))
        self.assertEqual(progress['last_disqualifying_utc'], utc(END-1))
        self.assertEqual(progress['not_before_utc'], utc(END + 7*DAY))
        self.assertEqual(data['requests'], 11)
        self.assertEqual(data['old_dispatches'], 2)
        self.assertFalse(data['eligible'])
        self.assertNotIn('private', json.dumps(progress))

    def test_missing_or_unclassified_evidence_does_not_produce_a_target_date(self):
        for events in ([], series()+['{}'], [series()[0], series()[-1]]):
            self.assertIsNone(report(events, CLEAR, now=END)['observation']['not_before_utc'])
        data = report(series()+[event(OK.replace('route=search', 'route=other'), END)], CLEAR, now=END)
        self.assertEqual(data['observation']['last_disqualifying_utc'], utc(END))
        self.assertEqual(data['observation']['not_before_utc'], utc(END+1+7*DAY))
        self.assertFalse(data['eligible'])

    def test_elapsed_cycle_never_substitutes_for_client_confirmation(self):
        data = report(series(), {'longest_cycle_seconds': DAY}, now=END)
        self.assertEqual(data['observation']['not_before_utc'], utc(END))
        self.assertEqual(data['observation']['minimum_seconds'], 7*DAY)
        self.assertEqual(data['observation']['cycle_seconds'], DAY)
        self.assertIn('cycle_observed', data['blockers'])
        self.assertIn('clients_verified', data['blockers'])
        self.assertIn('results_collected', data['blockers'])
        self.assertFalse(data['eligible'])
        long = report(series(), dict(CLEAR, longest_cycle_seconds=9*DAY), now=END)
        self.assertEqual(long['observation']['not_before_utc'], utc(T+9*DAY))
        self.assertFalse(long['eligible'])
        for cycle in (None, True, -5, 0, 10**50):
            bad = report(series(), dict(CLEAR, longest_cycle_seconds=cycle), now=END)
            self.assertIsNone(bad['observation']['not_before_utc'])
            self.assertFalse(bad['eligible'])

    def test_no_free_text_and_never_treat_unknown_as_zero(self):
        cases = [event(OK+' private-fixture'),event(OK.replace('route=search','route=private-fixture')),
                 event(OK.replace('native','private-fixture')),event(OK.replace('xyzsearch','private')),
                 event(OK,4102444800),'{', '[]',event(OK.replace('200', '0'))]
        result = report(cases+series(), CLEAR)
        self.assertEqual(result['unclassified'], len(cases))
        self.assertFalse(result['eligible'])
        self.assertNotIn('private',json.dumps(result))
        # Historical records lacked operation names for the stateful endpoints.
        self.assertFalse(report(series()+[event(OK.replace('route=search','route=other'))], CLEAR)['eligible'])


if __name__ == '__main__':
    unittest.main()
