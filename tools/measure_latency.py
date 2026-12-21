"""Paired timing for the isolated gateway fixture. Never point at a live gateway."""
import argparse
from contextlib import closing
from hashlib import sha256
from http.client import HTTPConnection
import json
import math
from pathlib import Path
import re
import sys
from statistics import median
from time import perf_counter

from evaluate_search import matches, valid_url
from mcp_http import mcp_client
from quality_gate import CASES, BENCHMARK, failures, summarize


def distribution(values):
    values = sorted(values)
    return dict(count=len(values), median=round(median(values), 3),
                p95=round(values[math.ceil(.95 * len(values))-1], 3),
                minimum=round(values[0], 3), maximum=round(values[-1], 3))


def alternating(rounds):
    for n in range(1, rounds + 1):
        for mode in (('fresh', 'reuse') if n % 2 else ('reuse', 'fresh')):
            yield n, mode


def compatible(first, second):
    if first != second:
        raise ValueError('results changed between measurements')


def check_search(reply, limit):
    web = reply.get('data', {}).get('web')
    if (reply.get('success') is not True or reply.get('fallbackUsed') is not False
            or not isinstance(web, list) or not 1 <= len(web) <= limit
            or not all(isinstance(hit, dict) and valid_url(hit.get('url')) for hit in web)):
        raise ValueError('failed, empty or non-local search')
    return [hit['url'] for hit in web]


def check_scrape(reply, expected):
    page = reply.get('data', {})
    text = page.get('markdown', '')
    if (reply.get('success') is not True or page.get('metadata', {}).get('bodySource') != expected
            or '所有者がスコープを抜けると値は破棄されます。' not in text
            or 'Each value has one owner.' not in text or 'privatecanary' in text):
        raise ValueError('page failed source or content checks')
    return sha256(text.encode()).hexdigest()


def post(conn, path, payload, new):
    # Only the disposable loopback proxy accepts the trial's synthetic identity.
    headers = {'Content-Type': 'application/json', 'X-Forwarded-For': '100.64.0.77',
               'Tailscale-User-Login': 'trial', 'Authorization': 'Bearer fc-trial'}
    body = json.dumps(payload).encode()
    start = perf_counter()
    if new:
        conn.close()
        conn.connect()
    elif conn.sock is None:
        raise ValueError('a reused connection was silently closed')
    connected = perf_counter()
    conn.request('POST', path, body, headers)
    response = conn.getresponse()
    first = perf_counter()
    data = response.read()
    end = perf_counter()
    if response.status != 200 or response.getheader('X-XYZSearch-Backend') != 'xyzsearch':
        raise ValueError(f'unexpected backend or status on {path} ({response.status})')
    timing = dict(total=(end-start)*1000, connect=(connected-start)*1000,
                  headers=(first-connected)*1000, read=(end-first)*1000,
                  app=int(response.getheader('X-Trial-App-Us'))/1000,
                  ready=int(response.getheader('X-Trial-Ready-Us'))/1000,
                  gets=int(response.getheader('X-Trial-Gets')), bytes=len(data))
    return json.loads(data), timing


def summary(samples):
    return {key: distribution([row[key] for row in samples]) for key in samples[0]}


def sdk_connection(port, reuse):
    # Exercise SDK transport using the very same /v2 payload and headers.
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'sdk' / 'python'))
    from rustxng import RustXNGClient
    return RustXNGClient(f'http://127.0.0.1:{port}', timeout=15, reuse_connections=reuse,
                         headers={'X-Forwarded-For': '100.64.0.77', 'Tailscale-User-Login': 'trial',
                                  'Authorization': 'Bearer fc-trial'})


def sdk_post(client, payload):
    start = perf_counter()
    status, headers, text = client._fetch('POST','/v2/search',json_body=payload)
    elapsed = (perf_counter()-start)*1000
    if status != 200 or headers.get('X-XYZSearch-Backend') != 'xyzsearch':
        raise ValueError('unexpected backend or status on the SDK route')
    return json.loads(text), dict(total=elapsed, app=int(headers['X-Trial-App-Us'])/1000,
                                   ready=int(headers['X-Trial-Ready-Us'])/1000,
                                   gets=int(headers['X-Trial-Gets']),bytes=len(text.encode()))


def searches(port, rounds, sdk=False):
    reference = None
    rows = []
    for n, mode in alternating(rounds):
        samples, results, ranks = [], [], {}
        client = (sdk_connection(port,mode=='reuse') if sdk else
                  HTTPConnection('127.0.0.1', port, timeout=15))
        with closing(client) as conn:
            for i, (keys, body, target) in enumerate(CASES):
                data, timing = (sdk_post(conn,body) if sdk else
                                post(conn, '/v2/search', body, mode == 'fresh' or not i))
                urls = check_search(data, body['limit'])
                if timing['gets'] or timing['ready']:
                    raise ValueError('explicit local search made an unexpected request')
                for key, wanted in zip(keys, target if isinstance(target, tuple) else [target], strict=True):
                    ranks[key] = next((k for k, url in enumerate(urls, 1) if matches(url, wanted)), 0)
                results.append(urls)
                samples.append(timing)
        if reference is not None:
            compatible(reference, results)
        reference = results
        scores = summarize(ranks)
        if failures(scores, None):
            raise ValueError('fixed-question quality gate failed')
        rows.append(dict(round=n, mode=mode, scores=scores, first=samples[0],
                         remaining=summary(samples[1:]), all=summary(samples)))
    return rows


def pages(port, origin, rounds):
    data = {}
    for name, expected in [('article','html'), ('next','next_js'), ('dynamic','browser')]:
        def fetch(conn, new):
            result, time = post(conn, '/v2/scrape', dict(url=origin + '/' + name, formats=['markdown']), new)
            if time['gets'] != 1 or time['ready'] <= 0:
                raise ValueError('expected one document and a readiness probe')
            return check_scrape(result, expected), time
        with closing(HTTPConnection('127.0.0.1', port, timeout=30)) as conn:
            digest, first = fetch(conn, True)
            observations = {'fresh': [], 'reuse': []}
            for _, mode in alternating(rounds):
                # Vary just one parameter. For JS, the browser fixture controls
                # the launch order and the HTTP connection always stays open.
                sample, time = fetch(conn, mode == 'fresh' and name != 'dynamic')
                compatible(digest, sample)
                observations[mode].append(time)
        data[name] = dict(first=first, sha256=digest, **{k:summary(v) for k,v in observations.items()})
    return data


def mcp(port, origin, rounds, token):
    call = mcp_client(f'http://127.0.0.1:{port}/agents/trial', token,
                      required={'search','multi_search','read_page'})
    def read():
        start = perf_counter()
        reply = call('read_page', url=origin + '/article')
        elapsed = (perf_counter()-start)*1000
        if '所有者がスコープを抜けると値は破棄されます。' not in reply['text']:
            raise ValueError('incomplete MCP page')
        return elapsed
    first = read()
    reads = [read() for _ in range(rounds)]
    samples = {'single': [], 'group': []}
    correct = 0
    for i in range(0, len(CASES), 5):
        group = CASES[i:i+5]
        queries = [case[1]['query'] for case in group]
        order = ('single','group') if i % 2 == 0 else ('group','single')
        answers = []
        for mode in order:
            start = perf_counter()
            if mode == 'group':
                reply = call('multi_search', queries=queries, limit=5, mode='local')['data']
            else:
                reply = [call('search', query=q, limit=5, mode='local') for q in queries]
            elapsed = (perf_counter()-start)*1000
            compatible([r['query'] for r in reply], queries)
            urls = []
            for r in reply:
                if r.get('fallback_used') is not False or not r['results']:
                    raise ValueError('empty or remote MCP response')
                urls.append([hit['url'] for hit in r['results']])
            samples[mode].append(elapsed)
            answers.append(urls)
        compatible(*answers)
        correct += len(queries)
    return dict(equal=correct, first=first, reads=distribution(reads),
                **{k: distribution(v) for k,v in samples.items()})


def cache_pair(peers, rounds):
    readers = {}
    for key, (port, origin, token) in peers.items():
        if (not 1024 <= port <= 65535 or
                not re.fullmatch(r'http://example\.com:[1-9][0-9]{3,4}', origin)):
            raise ValueError('expected disposable fixture')
        call = mcp_client(f'http://127.0.0.1:{port}/agents/trial',token,required={'read_page'})
        readers[key] = (origin + '/article', call)
    results = {key: [] for key in readers}
    reference = None
    for _, key in alternating(rounds + 1):
        url, call = readers[key]
        started = perf_counter()
        page = call('read_page', url=url)
        elapsed = (perf_counter() - started) * 1000
        if '所有者がスコープを抜けると値は破棄されます。' not in page['text']:
            raise ValueError('missing expected paragraph')
        if reference is not None:
            compatible(reference, page['text'])
        reference = page['text']
        results[key].append(elapsed)
    return {key:dict(first=samples[0], remaining=distribution(samples[1:]))
            for key,samples in results.items()}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('stage',choices=['search','sdk','pages','mcp','cache'])
    p.add_argument('--port',type=int,required=True)
    p.add_argument('--origin')
    p.add_argument('--agent-file',type=Path)
    p.add_argument('--cached-port',type=int)
    p.add_argument('--cached-origin')
    p.add_argument('--cached-agent-file',type=Path)
    p.add_argument('--rounds',type=int,default=5)
    args = p.parse_args()
    if args.rounds < 1 or not 1024 <= args.port <= 65535:
        p.error('provide a trial port and positive round count')
    if args.stage in ('search','sdk'):
        results = searches(args.port, args.rounds, args.stage == 'sdk')
    else:
        if not re.fullmatch(r'http://example\.com:[1-9][0-9]{3,4}', args.origin or ''):
            p.error('use the origin assigned by the test binary')
        if args.stage == 'pages':
            results = pages(args.port, args.origin, args.rounds)
        else:
            if not args.agent_file:
                p.error('supply the disposable trial agent file')
            token = args.agent_file.read_text().strip()
            if args.stage == 'cache':
                if not (args.cached_port and args.cached_origin and args.cached_agent_file):
                    p.error('provide the second fixture with page cache enabled')
                peers = {'fresh':(args.port, args.origin, token),
                         'reuse':(args.cached_port, args.cached_origin, args.cached_agent_file.read_text().strip())}
                results = cache_pair(peers,args.rounds)
            else:
                results = mcp(args.port, args.origin, args.rounds, token)
    print(json.dumps(dict(stage=args.stage,benchmark=BENCHMARK,results=results)))


if __name__ == '__main__':
    main()
