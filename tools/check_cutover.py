"""Smoke-test a deployed gateway from the designated Tailscale canary.

Use fixed public examples only. Do not follow redirects or send credentials.
Each request is submitted exactly once.
"""
import argparse
from http.client import HTTPConnection, HTTPSConnection
import json

from compare_firecrawl import BOOKS, EXAMPLE, SAMPLE, evaluate, marker, origin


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
            print(f'{path} {backend or "blocked"} HTTP {status}')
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
                       dict(query, limit=1, scrapeOptions=dict(formats=['markdown'])), new)
        if result.get('fallbackUsed') is not False or 'Python' not in result['data']['web'][0]['markdown']:
            raise ValueError('Expected local search with Markdown')
        probe(server, '/v2/scrape', dict(SAMPLE, skipTlsVerification=True), None, 422)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--origin', required=True, type=origin)
    parser.add_argument('--stage', required=True, choices=('legacy', 'canary', 'search', 'live'))
    args = parser.parse_args()
    check(args.origin, args.stage)


if __name__ == '__main__':
    main()
