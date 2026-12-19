"""Measure two isolated XYZSearch builds with the same 10-page test index."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from statistics import median
from time import monotonic

from compare_firecrawl import origin, request


def measure(server, token, concurrency):
    def search(i):
        query, language = ('Python tutorial', '3') if i % 2 else ('Python チュートリアル', 'ja/3')
        body = dict(query=query, mode='local', limit=2)
        start = monotonic()
        status, response = request(server, token, '/v2/search', body, 10)
        elapsed = (monotonic() - start) * 1000
        expected = f'https://docs.python.org/{language}/tutorial/'
        if (status != 200 or response.get('fallbackUsed') is not False or
                not any(hit['url'].startswith(expected) for hit in response['data']['web'])):
            raise ValueError('Unexpected local search result')
        return elapsed

    with ThreadPoolExecutor(concurrency) as pool:
        return round(sorted(pool.map(search, range(100)))[94], 2)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--previous', required=True, type=origin)
    parser.add_argument('--candidate', required=True, type=origin)
    args = parser.parse_args()
    servers = {
        'previous': (args.previous, os.getenv('XYZ_PREVIOUS_TOKEN')),
        'candidate': (args.candidate, os.getenv('XYZ_MCP_TOKEN')),
    }
    if not all(token for _, token in servers.values()):
        parser.error('set XYZ_PREVIOUS_TOKEN and XYZ_MCP_TOKEN')
    if args.previous.netloc == args.candidate.netloc:
        parser.error('specify two different servers')

    samples = {name: {1: [], 5: []} for name in servers}
    for run in range(5):
        for name in (reversed(servers) if run % 2 else servers):
            for concurrency, values in samples[name].items():
                values.append(measure(*servers[name], concurrency))
    print(json.dumps({name: {n: dict(p95_ms=values, median_ms=median(values))
                             for n, values in runs.items()} for name, runs in samples.items()}, indent=2))


if __name__ == '__main__':
    main()
