"""Summarize the cutover unit's JSON journal without storing raw log lines.

Only fixed categories, UTC times, integer duration totals and counts leave the
parser. This is an advisory check. It cannot stop or reconfigure a service.
"""
import argparse
from collections import Counter
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import sys
import time

DAY = 86400
STATELESS = {'search', 'map', 'scrape', 'scrape_v1'}
OPERATIONS = STATELESS | set("""
mcp other
crawl crawl_status crawl_cancel batch batch_status batch_cancel
browser browser_close browser_execute interact interact_close interact_execute
extract agent
""".split())
LEGACY_ONLY_OPERATIONS = set("""
root production_check liveness readiness search_v1 map_v1 scrape_status
crawl_preview crawl_active crawl_ongoing crawl_errors batch_errors
extract_status agent_status agent_cancel browser_list interact_list
browser_replay interact_replay browser_replay_page interact_replay_page
""".split())
LEGACY_OPERATIONS = OPERATIONS | LEGACY_ONLY_OPERATIONS
OPERATIONS_BY_REASON = {
    'primary_unreachable': {'search'},
    'translated': STATELESS,
    'legacy_only': LEGACY_OPERATIONS,
    'static': {'root'},
    # Only a historical Firecrawl dispatch may retain a malformed reason.
    'invalid': LEGACY_OPERATIONS,
}
LEGACY_REASONS = set("""
legacy_only noncanonical content unverified_identity rollout_stage unknown_field
unsupported_value unsupported_locale source_combination not_ready
""".split())
DENIAL_STATUSES = {
    **{reason: {422} for reason in LEGACY_REASONS},
    'legacy_only': {409}, 'unverified_identity': {403},
    'rollout_stage': {503}, 'not_ready': {503},
    'blocked': {400, 403, 413, 415, 422}, 'cycle': {508},
}
REASONS = {
    'xyzsearch': {'native', 'translated'},
    'standby': {'primary_unreachable'},
    # The gateway's own reply to GET /.
    'edge': {'static'},
    'firecrawl': LEGACY_REASONS,
    'none': DENIAL_STATUSES.keys(),
}
LINE = re.compile(
    r'(?:\d{4}/\d\d/\d\d \d\d:\d\d:\d\d )?'
    r'backend=(firecrawl|xyzsearch|standby|edge|none) route=([a-z0-9_]+) '
    r'status=([1-5][0-9]{2}) ms=(\d{1,10})(?: reason=([^\s=]*))?', re.ASCII)
CONFIRM = ('cycle_observed', 'coverage_verified', 'clients_verified', 'authority_verified',
           'required_scenarios_passed', 'external_fallback_verified', 'local_standby_verified',
           'results_collected')
ZERO = ('pending_jobs', 'live_sessions', 'outstanding_results', 'required_gaps',
        'legacy_attempts_under_isolation', 'duplicate_submissions', 'credential_leaks')


def utc(second):
    return datetime.fromtimestamp(second, timezone.utc).isoformat().replace('+00:00','Z')


def cause(reason):
    if reason in ('unknown', 'invalid'):
        return "unknown"
    if reason == 'not_ready':
        return 'outage'
    if reason in ('unverified_identity', 'rollout_stage'):
        return 'rollout'
    return 'unsupported'


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError
    return obj


def reject_constant(_):
    raise ValueError


def load_json(text):
    return json.loads(text, object_pairs_hook=unique_object, parse_constant=reject_constant)


def parse_operation(message, *, historical=False):
    match = LINE.fullmatch(message)
    if not match:
        raise ValueError
    backend, op, status, ms, reason = match.groups()
    if reason is not None and reason not in REASONS[backend]:
        if backend != 'firecrawl' or not reason.isprintable():
            raise ValueError
        reason = 'invalid'
    if op not in OPERATIONS_BY_REASON.get(reason, OPERATIONS):
        raise ValueError
    status = int(status)
    if backend == 'none' and reason is not None and status not in DENIAL_STATUSES[reason]:
        raise ValueError
    if backend == 'edge' and (reason is None or status != 200):
        raise ValueError
    if not historical and (op == 'other' or reason in (None, 'invalid')):
        raise ValueError
    return backend, op, status, int(ms), reason or "unknown"


def parse(line, now):
    if len(line) > 65536:
        raise ValueError
    record = load_json(line)
    message = record['MESSAGE']
    if not isinstance(message, str):
        raise ValueError
    if 'backend=' not in message and record.get('_COMM') == 'systemd':
        # Startup/shutdown messages are not requests.
        return None
    operation = parse_operation(message, historical=True)
    raw = record['__REALTIME_TIMESTAMP']
    if not isinstance(raw, str) or not re.fullmatch(r'[0-9]{15,17}', raw):
        raise ValueError
    stamp = int(raw) // 1000000
    if not 946684800 <= stamp <= now:
        raise ValueError
    return stamp, *operation


def observation(first, last_legacy, last_conflict, cycle, *, reliable):
    """Report only a lower bound. Never discard a failed part of the window."""
    interval = cycle if type(cycle) is int and cycle > 0 else None
    minimum = max(7 * DAY, interval) if interval else None
    bound = None
    if reliable and first is not None and minimum:
        # Timestamps and window boundaries have one-second resolution. A
        # restart within a second that contained a handoff cannot be proven.
        start = last_conflict + 1 if last_conflict is not None else first
        try:
            bound = utc(start + minimum)
        except (OverflowError, OSError, ValueError):
            interval = minimum = None
    return dict(cycle_seconds=interval, minimum_seconds=minimum, not_before_utc=bound,
                last_legacy_utc=utc(last_legacy) if last_legacy else None,
                last_disqualifying_utc=utc(last_conflict) if last_conflict else None)


def report(lines, checks=None, *, now=None, since=None):
    now = int(time.time()) if now is None else now
    checks = checks if isinstance(checks, dict) else {}
    counts, old_by_cause = Counter(), Counter()
    first = last = last_legacy = last_conflict = None
    dates, buckets = set(), {}
    for line in lines:
        try:
            row = parse(line, now)
        except (KeyError, TypeError, ValueError, RecursionError):
            counts['bad'] += 1
            continue
        if row is None:
            continue
        stamp, backend, op, status, ms, reason = row
        if since is not None and stamp < since:
            continue
        day = stamp // DAY
        key = (day, backend, op, reason)
        if key not in buckets:
            # Hard bound even when a long, malformed export is supplied.
            if len(buckets) >= 50000:
                counts['bad'] += 1
                continue
            buckets[key] = dict(day=utc(stamp)[:10], backend=backend, operation=op,
                                reason=reason, successes=0, failures=0, ms_sum=0, ms_max=0)
        bucket = buckets[key]
        bucket['successes' if 200 <= status < 300 else 'failures'] += 1
        bucket['ms_sum'] += ms
        bucket['ms_max'] = max(bucket['ms_max'], ms)
        dates.add(day)
        first = min(first, stamp) if first is not None else stamp
        last = max(last, stamp) if last is not None else stamp
        counts['requests'] += 1
        if reason == 'unknown':
            counts['missing_reason'] += 1
        if reason == 'invalid':
            counts['bad'] += 1
        if op == 'other':
            counts['unknown_operation'] += 1
        if backend == 'firecrawl':
            old_by_cause[cause(reason)] += 1
            last_legacy = max(last_legacy or stamp, stamp)
        if backend == 'standby':
            counts['standby'] += 1
        refused = backend == 'none' and reason not in ('blocked', 'unknown')
        if refused:
            counts['blocked'] += 1
        if backend == 'firecrawl' or refused or reason == 'unknown' or op == 'other':
            last_conflict = max(last_conflict or stamp, stamp)

    blockers = []
    elapsed = last - first if first is not None else 0
    if last is None or now - last > DAY:
        blockers.append('stale_report')
    if first is None or checks.get('first_utc') != utc(first) or checks.get('last_utc') != utc(last):
        blockers.append('different_observation_window')
    if elapsed < 7 * DAY:
        blockers.append('under_seven_days')
    cycle = checks.get('longest_cycle_seconds')
    if type(cycle) is not int or not 0 < cycle <= elapsed:
        blockers.append('longest_cycle_seconds')
    contiguous = bool(dates) and len(dates) == max(dates) - min(dates) + 1
    if not contiguous:
        blockers.append('missing_days')
    if counts['bad'] or counts['unknown_operation'] or counts['missing_reason']:
        blockers.append('unclassified')
    if old_by_cause or counts['blocked']:
        blockers.append('legacy_dependency_or_cycle')
    blockers.extend(k for k in CONFIRM if checks.get(k) is not True)
    blockers.extend(k for k in ZERO if type(checks.get(k)) is not int or checks[k] != 0)
    recovery = checks.get('rollback_seconds')
    if type(recovery) not in (float, int) or not 0 <= recovery <= 300:
        blockers.append('rollback_seconds')
    progress = observation(first, last_legacy, last_conflict, cycle,
                           reliable=contiguous and not counts['bad'])
    return dict(eligible=not blockers, observation=progress,
                blockers=blockers, requests=counts['requests'],
                first_utc=utc(first) if first else None, last_utc=utc(last) if last else None,
                elapsed_seconds=elapsed, unclassified=counts['bad'],
                unknown_operation=counts['unknown_operation'], missing_reason=counts['missing_reason'],
                standby=counts['standby'],
                old_dispatches=sum(old_by_cause.values()), old_by_cause=dict(old_by_cause),
                blocked_handoffs=counts['blocked'], buckets=[buckets[k] for k in sorted(buckets)])


def dashboard(lines, *, now=None):
    """Export only counts. Dates without observations are deliberately absent."""
    now = int(time.time()) if now is None else now
    data = report(lines, now=now, since=(now // DAY - 6) * DAY)
    days = {}
    excluded = data["unclassified"]
    for row in data["buckets"]:
        day = int(datetime.fromisoformat(row["day"]).replace(tzinfo=timezone.utc).timestamp())
        total = days.setdefault(day, dict(day=day, requests=0, firecrawl=0, standby=0,
                                          blocked=0, missing_reason=0))
        n = row["successes"] + row["failures"]
        total["requests"] += n
        field = {"firecrawl":"firecrawl", "standby":"standby", "none":"blocked"}.get(row["backend"])
        if field:
            total[field] += n
        if row["reason"] == "unknown":
            total["missing_reason"] += n
        if row["reason"] == "invalid":
            excluded -= n

    def second(value):
        return int(datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()) if value else None

    return dict(schema=1, first=second(data["first_utc"]), last=second(data["last_utc"]),
                unclassified=excluded, days=list(days.values()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--checks', type=Path, help='operator attestations for this exact export')
    parser.add_argument('--require-eligible', action='store_true')
    parser.add_argument('--dashboard', action='store_true',
                        help='export the most recent seven UTC days as counts only')
    args = parser.parse_args()
    if args.dashboard:
        if args.checks or args.require_eligible:
            parser.error('--dashboard cannot be combined with eligibility checks')
        print(json.dumps(dashboard(sys.stdin), separators=(',', ':')))
        return 0
    try:
        checks = load_json(args.checks.read_text()) if args.checks else None
    except (ValueError, RecursionError, OSError):
        parser.error('cannot read attestation')
    result = report(sys.stdin, checks)
    print(json.dumps(result, sort_keys=True, indent=2))
    return int(args.require_eligible and not result['eligible'])


if __name__ == '__main__':
    sys.exit(main())
