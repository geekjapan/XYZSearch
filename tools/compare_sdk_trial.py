"""Alternate firecrawl-py 4.63 calls between dedicated, disposable loopback instances.

The reference must use deploy/trial/firecrawl.yaml with sample-search. Use an
isolated, indexed --profile clean candidate. Results contain no request text,
job identities, API keys, document bodies or individual error messages.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from importlib.metadata import version
import json
import math
import os
from pathlib import Path
import re
from statistics import median
import time

from firecrawl import Firecrawl
from firecrawl.v2.types import PaginationConfig
from compare_firecrawl import BOOKS, EXAMPLE, JS, origin


def local(name):
    dest = origin(os.environ[name])
    if dest.hostname != '127.0.0.1' or not dest.port or dest.scheme != 'http':
        raise ValueError('requires a disposable loopback service on a dedicated port')
    return dest.geturl().rstrip('/')


def client(base, token):
    return Firecrawl(api_key=token, api_url=base, max_retries=1)


def search(instance):
    hits = instance.search('Python tutorial', limit=2, timeout=15000).web
    return len(hits) == 2 and all(hit.url.startswith('https://docs.python.org/') for hit in hits)


def measure(action):
    start = time.monotonic()
    failure = None
    try:
        if not action():
            failure = 'unexpected_result'
    except Exception as error:
        failure = type(error).__name__ + '-' + str(getattr(error, 'status_code', None))
    return round((time.monotonic() - start) * 1000, 3), failure


def summary(series):
    successful = sorted(ms for ms, error in series if not error)
    return dict(attempts=len(series), successes=len(successful),
                median_ms=round(median(successful), 3) if successful else None,
                p95_ms=successful[math.ceil(len(successful)*.95)-1] if successful else None,
                failures=sorted({error for _, error in series if error}))


def load(both, count, concurrency):
    samples = {name: [] for name in both}
    # Each worker keeps its own SDK instance. Alternate fixed-size rounds.
    clients = {name: [client(*pair) for _ in range(concurrency)] for name, pair in both.items()}
    with ThreadPoolExecutor(max_workers=concurrency) as pool:
        for iteration in range(count // concurrency + 1):
            for name in (list(both) if iteration % 2 == 0 else list(reversed(both))):
                group = list(pool.map(lambda c: measure(lambda: search(c)), clients[name]))
                if iteration:
                    samples[name].extend(group)
    results = {name: summary(series) for name, series in samples.items()}
    old, new = results['reference'], results['candidate']
    results['passed'] = (old['successes'] == count and new['successes'] >= count * .99
                         and new['p95_ms'] <= old['p95_ms'] * 1.2)
    return results


def job(c, base, kind, checks, count=1):
    if kind == 'crawl':
        start = c.start_crawl(BOOKS if count > 1 else EXAMPLE, limit=count, max_discovery_depth=1)
        poll = c.get_crawl_status
    else:
        start = c.start_batch_scrape([EXAMPLE], formats=['markdown'])
        poll = c.get_batch_scrape_status
    if not re.fullmatch(r'[A-Za-z0-9_-]{1,128}', start.id):
        raise ValueError('invalid job id')
    path = 'crawl' if kind == 'crawl' else 'batch/scrape'
    expected = f'{base}/v2/{path}/{start.id}'
    # A different advertised origin is a migration finding, never a destination.
    checks['job_url_matches_entry'] = start.url == expected
    checks['cursor_pages'] = 0
    until = time.monotonic() + 90
    while time.monotonic() < until:
        result = poll(start.id, pagination_config=PaginationConfig(auto_paginate=False))
        if result.status != 'scraping':
            break
        time.sleep(.4)
    else:
        raise TimeoutError()
    data = list(result.data)
    nxt = result.next
    while nxt:
        if (kind != 'crawl' or len(data) >= count or checks['cursor_pages'] >= count
                or not nxt.startswith(expected + '?')):
            raise ValueError('different cursor origin')
        part = c.get_crawl_status_page(nxt)
        data.extend(part.data)
        checks['cursor_pages'] += 1
        if part.next == nxt or not part.data:
            raise ValueError('non-advancing cursor')
        nxt = part.next
    return (result.status == 'completed' and result.completed == count and len(data) == count
            and len({item.metadata.source_url for item in data}) == count
            and all(item.markdown for item in data))


def public(both, long_crawl):
    operations = {
        'search': lambda c, _: search(c),
        'scrape': lambda c, _: 'documentation examples' in c.scrape(
            EXAMPLE, formats=['markdown', 'links'], timeout=11000, max_age=0,
            skip_tls_verification=False).markdown.lower(),
        'v1': lambda c, _: 'documentation examples' in c.v1.scrape_url(
            EXAMPLE, formats=['markdown']).markdown.lower(),
        'map': lambda c, _: len([link for link in c.map(BOOKS, limit=3).links
                                  if link.url.startswith(BOOKS)]) == 3,
        'render': lambda c, _: 'Albert Einstein' in c.scrape(
            JS, formats=['markdown'], timeout=15000, max_age=0).markdown,
        'crawl': None,
        'batch': None,
    }
    if long_crawl:
        operations['crawl12'] = None
    results = {}
    for i, (kind, operation) in enumerate(operations.items()):
        results[kind] = {}
        for name in (list(both) if i % 2 == 0 else list(reversed(both))):
            base, token = both[name]
            c = client(base, token)
            checks = {}
            if operation:
                outcome = measure(lambda: operation(c, base))
            else:
                outcome = measure(lambda: job(c, base, kind.removesuffix('12'), checks,
                                              12 if kind == 'crawl12' else 1))
            results[kind][name] = {**summary([outcome]), **checks}
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--load', action='store_true')
    parser.add_argument('--public', action='store_true', help='makes a few bounded public demo requests')
    parser.add_argument('--long-crawl', action='store_true', help='also permit a 12-page books demo')
    args = parser.parse_args()
    if not (args.load or args.public) or (args.long_crawl and not args.public):
        parser.error('select --load and/or --public')
    if version('firecrawl-py') != '4.63.0':
        parser.error('requires firecrawl-py 4.63.0')
    os.environ['NO_PROXY'] = os.environ['no_proxy'] = '127.0.0.1'
    both = dict(reference=(local('FIRE_BASE'), 'fc-demo'),
                candidate=(local('XYZ_BASE'), os.environ['XYZ_MCP_TOKEN']))
    if both['reference'][0] == both['candidate'][0]:
        parser.error('choose distinct disposable origins')
    report = {}
    if args.load:
        report['search'] = {level: load(both, 100, level) for level in (1, 5)}
    if args.public:
        report['public'] = public(both, args.long_crawl)
    if pid := os.getenv('TRIAL_PID'):
        status = Path(f'/proc/{int(pid)}/status').read_text()
        report['candidate_peak_rss_kib'] = int(next(line.split()[1] for line in status.splitlines()
                                                  if line.startswith('VmHWM:')))
    print(json.dumps(report, indent=2))
    if (any(not row['passed'] for row in report.get('search', {}).values()) or
            any(row['candidate']['successes'] == 0
                or not row['candidate'].get('job_url_matches_entry', True)
                for row in report.get('public', {}).values())):
        raise SystemExit(1)


if __name__ == '__main__':
    main()
