"""Smoke-test a deployed gateway from the designated Tailscale canary.

Use fixed public examples only. Do not follow redirects or send credentials.
Each request is submitted exactly once.
"""
import argparse
from http.client import HTTPConnection, HTTPSConnection
import json
import time

from compare_firecrawl import BOOKS, EXAMPLE, JS, SAMPLE, evaluate, marker, origin, rendered_page


def probe(server, path, body, backend, status=200):
    client = HTTPSConnection if server.scheme == 'https' else HTTPConnection
    conn = client(server.hostname, server.port, timeout=45)
    try:
        if body is None:
            conn.request('GET', path)
        else:
            conn.request('POST', path, json.dumps(body), {'Content-Type': 'application/json'})
        with conn.getresponse() as response:
            actual = response.getheader('X-XYZSearch-Backend')
            if response.status != status or actual != backend:
                raise ValueError(f'{path} expected {backend} HTTP {status}, got '
                                 f'{actual if actual in ("firecrawl", "xyzsearch") else "unknown"} '
                                 f'HTTP {response.status}')
            label = backend or ('direct' if status == 200 else 'blocked')
            print(f'{path} {label} HTTP {status}')
            if status == 200:
                reply = json.loads(response.read(4_000_000))
                if reply.get('success') is not True:
                    raise ValueError(f'{path} did not report success')
                return reply
    finally:
        conn.close()


def check(server, stage):
    old, new = 'firecrawl', 'xyzsearch'
    search = old if stage == 'legacy' else new
    discovery = new if stage in ('search', 'live') else old
    scrape = new if stage == 'live' else old
    query = dict(query='Python tutorial', limit=2)
    result = probe(server, '/v2/search', query, search)
    if search == new and not evaluate('search', result, True)['passed']:
        raise ValueError('Expected two hits from the local tutorial index')
    if search == old and 'fallbackUsed' in result:
        raise ValueError('Unexpected XYZSearch response on the original route')

    # Never send an unsupported local-only request until the gateway is confirmed.
    probe(server, '/v2/search', dict(query, mode='local', limit=11), None, 422)
    probe(server, '/agents/agent/mcp', {}, None, 403)
    probe(server, '/v2/crawl/00000000-0000-4000-8000-000000000000', None, old, 404)
    result = probe(server, '/v2/map', dict(url=BOOKS, limit=3), discovery)
    if not evaluate('map', result, discovery == new)['passed']:
        raise ValueError('Unexpected Map scope, warning or link count')
    for path in ('/v2/scrape', '/v1/scrape'):
        sample = SAMPLE if path == '/v2/scrape' else dict(url=EXAMPLE, formats=['markdown'])
        result = probe(server, path, sample, scrape)
        if not marker(result['data']):
            raise ValueError(f'Example text missing on {path}')
    if stage == 'live':
        result = probe(server, '/v2/search',
                       dict(query, limit=1, timeout=15000, scrapeOptions=dict(formats=['markdown'])), new)
        if result.get('fallbackUsed') is not False or 'Python' not in result['data']['web'][0]['markdown']:
            raise ValueError('Expected local search with Markdown')
        probe(server, '/v2/scrape', dict(SAMPLE, skipTlsVerification=True), None, 422)


def compare_scrapes(baseline, gateway):
    """Sample direct Firecrawl and the live route, including transport time."""
    if baseline.netloc.lower() == gateway.netloc.lower():
        raise ValueError('Use the direct Firecrawl origin for the baseline')
    servers = [('firecrawl', baseline, None), ('xyzsearch', gateway, 'xyzsearch')]
    pages = {'js': JS, 'static': 'https://quotes.toscrape.com/'}
    samples = {page: {name: [] for name, _, _ in servers} for page in pages}
    for run in range(3):
        for page, url in pages.items():
            payload = dict(url=url, formats=['rawHtml', 'markdown'], maxAge=0,
                           storeInCache=False, timeout=20000, skipTlsVerification=False)
            for name, server, backend in (reversed(servers) if run % 2 else servers):
                start = time.monotonic()
                reply = probe(server, '/v2/scrape', payload, backend)
                elapsed = round((time.monotonic() - start) * 1000, 2)
                data = reply['data']
                if not rendered_page(data, url)['passed'] or 'Albert Einstein' not in data['markdown']:
                    raise ValueError(f'Incorrect {page} document from {name}')
                samples[page][name].append(elapsed)
                time.sleep(2)
    return samples


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--origin', required=True, type=origin)
    parser.add_argument('--stage', required=True, choices=('legacy', 'canary', 'search', 'live'))
    parser.add_argument('--compare-scrapes', metavar='FIRECRAWL_ORIGIN', type=origin,
                        help='also time three pairs per public sample against direct Firecrawl')
    args = parser.parse_args()
    if args.compare_scrapes and args.stage != 'live':
        parser.error('Scrape comparisons require the live stage')
    check(args.origin, args.stage)
    if args.compare_scrapes:
        print(json.dumps({'milliseconds': compare_scrapes(args.compare_scrapes, args.origin)}))


if __name__ == '__main__':
    main()
