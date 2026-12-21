"""Compare fixed public examples on trusted Firecrawl and XYZSearch origins.

Use XYZ_MCP_TOKEN for XYZSearch and optionally FIRECRAWL_API_KEY for Firecrawl.
The baseline search may contact external engines. Timings are single samples.
"""
import argparse
from datetime import datetime
from html.parser import HTMLParser
from http.client import HTTPConnection, HTTPSConnection, HTTPException
import json
import os
import re
import time
from urllib.parse import urlsplit

EXAMPLE = 'https://example.org/'
JS = 'https://quotes.toscrape.com/js/'
BOOKS = 'https://books.toscrape.com/'
SAMPLE = dict(url=EXAMPLE, formats=['markdown', 'links'])
CASES = {
    'anonymous': ('/v2/scrape', SAMPLE),
    'scrape': ('/v2/scrape', SAMPLE),
    'v1': ('/v1/scrape', dict(url=EXAMPLE, formats=['markdown'])),
    'options': ('/v2/scrape', dict(SAMPLE, timeout=30000, maxAge=3600000, skipTlsVerification=False)),
    'render': ('/v2/scrape', dict(url=JS, formats=['rawHtml'], timeout=11000,
                                maxAge=0, onlyMainContent=False, skipTlsVerification=False)),
    'search': ('/v2/search', dict(query='Python tutorial', limit=2)),
    'map': ('/v2/map', dict(url=BOOKS, limit=3)),
}
JOBS = {
    'crawl': ('/v2/crawl', dict(url=EXAMPLE, limit=1, maxDiscoveryDepth=1)),
    'batch': ('/v2/batch/scrape', dict(urls=[EXAMPLE], formats=['markdown'])),
}


def origin(url):
    try:
        parsed = urlsplit(url)
        if (parsed.scheme in ('http', 'https') and parsed.hostname and parsed.username is None
                and parsed.path in ('', '/') and not parsed.query and not parsed.fragment and parsed.port != 0):
            return parsed
    except ValueError:
        pass
    raise argparse.ArgumentTypeError('supply an HTTP(S) origin without credentials')


def request(server, token, path, body, timeout):
    connection = HTTPSConnection if server.scheme == 'https' else HTTPConnection
    # A new direct connection for each request. Ignore proxy settings and redirects.
    client = connection(server.hostname, server.port, timeout=timeout)
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    try:
        if body is None:
            client.request('GET', path, headers=headers)
        else:
            client.request('POST', path, json.dumps(body), headers)
        with client.getresponse() as response:
            if response.status != 200:
                return response.status, {}
            data = json.loads(response.read(4_000_000))
            if not isinstance(data, dict):
                raise ValueError
            return response.status, data
    finally:
        client.close()


def marker(document):
    text = document.get('markdown')
    return isinstance(text, str) and 'documentation examples' in text.lower()


class RenderedAuthor(HTMLParser):
    # The unrendered page contains the same name in a JavaScript data literal.
    author = False
    found = False

    def handle_starttag(self, tag, attrs):
        if tag == 'small':
            self.author = 'author' in (dict(attrs).get('class') or '').split()

    def handle_endtag(self, tag):
        if tag == 'small':
            self.author = False

    def handle_data(self, data):
        if self.author and ' '.join(data.split()) == 'Albert Einstein':
            self.found = True


def valid_job_timing(page):
    duration = page.get('duration')
    if type(duration) not in (float, int) or duration < 0:
        return False
    try:
        start, end = (datetime.fromisoformat(page[key].replace('Z', '+00:00'))
                      for key in ('createdAt', 'completedAt'))
    except (AttributeError, KeyError, TypeError, ValueError):
        return False
    if start.tzinfo is None or end.tzinfo is None or start > end:
        return False
    seconds = (end - start).total_seconds()
    return seconds - .001 <= duration <= seconds + .001


def poll(server, token, path, reply, result, deadline):
    job = reply['id']
    if not re.fullmatch(r'[a-zA-Z0-9_-]{1,128}', job):
        raise ValueError
    path += '/' + job
    result['url_matches'] = reply.get('url') == f'{server.scheme}://{server.netloc}{path}'
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError
        status, page = request(server, token, path, None, remaining)
        result['poll_status'] = status
        if status != 200 or page.get('success') is not True:
            return
        if page['status'] not in ('scraping', 'queued', 'running'):
            documents = page.get('data', [])
            found = len(documents) == 1 and marker(documents[0])
            complete = page['status'] == 'completed' and page.get('completed') == page.get('total') == 1
            timing = valid_job_timing(page)
            result.update(count=len(documents), marker=found, completed=complete, timing_fields=timing,
                          passed=found and complete and timing and result['url_matches'])
            return
        time.sleep(.5)


def rendered_page(data, url):
    author = RenderedAuthor()
    author.feed(data['rawHtml'])
    author.close()
    meta = data.get('metadata', {})
    status_ok = meta.get('statusCode') == 200
    correct = meta.get('url') == url
    return dict(marker=author.found, status_ok=status_ok, url_ok=correct,
                passed=author.found and correct and status_ok)


def evaluate(name, reply, candidate):
    if name == 'map':
        links = reply['links']
        urls = {item['url'] for item in links}
        warning = bool(reply.get('warning'))
        valid = len(urls) == len(links) <= 3 and all(url.startswith(BOOKS) for url in urls)
        return dict(count=len(links), warning=warning,
                    passed=valid and (bool(links) or (not candidate and warning)))
    data = reply['data']
    if name == 'search':
        if not candidate and 'fallbackUsed' in reply:
            return dict(passed=False, error='baseline appears to route to XYZSearch')
        urls = [item['url'] for item in data['web']]
        docs = any(url.startswith('https://docs.python.org/') for url in urls)
        local = reply.get('fallbackUsed') is False
        return dict(count=len(urls), docs=docs, local=local if candidate else None,
                    passed=len(set(urls)) == len(urls) == 2 and docs and (not candidate or local))
    if name == 'render':
        return rendered_page(data, JS)
    meta = data.get('metadata', {})
    status_ok = meta.get('statusCode') == 200
    found = marker(data)
    if name == 'v1':
        return dict(marker=found, passed=found)
    stamp = isinstance(meta.get('scrapeId'), str) and bool(meta['scrapeId'].strip())
    html = meta.get('contentType', '').startswith('text/html')
    links = isinstance(data.get('links'), list)
    return dict(marker=found, scrape_id=stamp, html=html, links=links, status_ok=status_ok,
                passed=found and stamp and html and links and status_ok)


def probe(server, token, candidate, name, path, body):
    start = time.monotonic()
    result = dict(status=None, passed=False)
    try:
        status, reply = request(server, None if name == 'anonymous' else token, path, body, 45)
        result['status'] = status
        if name == 'anonymous' and (candidate or status == 401 and token):
            result['passed'] = status == 401
        elif status == 200 and reply.get('success') is True:
            if name in JOBS:
                poll(server, token, path, reply, result, start + 45)
            else:
                result.update(evaluate(name, reply, candidate))
    except (OSError, HTTPException, ValueError, KeyError, TypeError, AttributeError, RecursionError) as error:
        result['error'] = type(error).__name__
    result['elapsed_ms'] = round((time.monotonic() - start) * 1000, 2)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--baseline', type=origin, required=True)
    parser.add_argument('--candidate', type=origin, required=True)
    parser.add_argument('--jobs', action='store_true',
                        help='submit one crawl and one batch per server, check their output and elapsed seconds')
    args = parser.parse_args()
    token = os.environ.get('XYZ_MCP_TOKEN')
    if not token:
        parser.error('set XYZ_MCP_TOKEN')
    report = {'baseline': {}, 'candidate': {}}
    passed = True
    cases = CASES | JOBS if args.jobs else CASES
    for name, (path, body) in cases.items():
        old = probe(args.baseline, os.getenv('FIRECRAWL_API_KEY'), False, name, path, body)
        if name == 'search':
            body = dict(body, mode='local')
        new = probe(args.candidate, token, True, name, path, body)
        report['baseline'][name] = old
        report['candidate'][name] = new
        passed = passed and old['passed'] and new['passed']
    print(json.dumps(dict(passed=passed, **report), indent=2))
    return 0 if passed else 1


if __name__ == '__main__':
    raise SystemExit(main())
