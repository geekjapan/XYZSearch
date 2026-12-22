"""Rehearse gateway isolation with disposable processes, never a production entry."""
import argparse
from collections import Counter
from contextlib import ExitStack
from http.client import HTTPConnection
from http.server import HTTPServer, BaseHTTPRequestHandler
from importlib.metadata import version
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
from threading import Thread
import time
from unittest.mock import patch

from compare_firecrawl import BOOKS, EXAMPLE, JS, origin
from compare_sdk_trial import client, job
from test_sdk_completion import Worker, HOST, HOOK
from test_sdk_lifecycle import wait
from test_trial_sessions import run as session_checks
from retirement_trial import exercise_roles, role_settings, verify_operations


def endpoint():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return origin('http://127.0.0.1:' + str(sock.getsockname()[1]))


def stop(p):
    if p.poll() is None:
        p.terminate()
        p.wait(timeout=15)


def ready(p, addr):
    for _ in range(180):
        if p.poll() is not None:
            raise RuntimeError('trial process stopped')
        try:
            with socket.create_connection((addr.hostname, addr.port), timeout=1):
                return
        except ConnectionRefusedError:
            time.sleep(.05)
    raise TimeoutError('trial process not ready')


def start_server(stack, port, handler):
    server = HTTPServer(('127.0.0.1', port), handler)
    stack.callback(server.server_close)
    Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return server


def rehearsal(args, root, stack):
    compat, operator, observer = ['xyz_' + secrets.token_hex(20) for _ in range(3)]
    main, entry = endpoint(), endpoint()
    while main.port == entry.port:
        entry = endpoint()
    stage = root/'stage'
    stage.write_text('legacy')
    out = stack.enter_context((root/'operations').open('wb'))

    class Legacy(BaseHTTPRequestHandler):
        attempts = submissions = leaks = 0

        def handle(self):
            Legacy.attempts += 1
            super().handle()

        def log_message(self, *args):
            pass

        def do_POST(self):
            Legacy.submissions += 1
            if any(key in str(self.headers) for key in (compat, operator, observer)):
                Legacy.leaks += 1
            assert self.path == '/v2/search'
            self.rfile.read(int(self.headers['Content-Length']))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"success":true}')

    old = start_server(stack, 0, Legacy)
    env = dict(HOME=str(root), PATH=os.environ['PATH'], RUST_LOG='error',
               XYZ_ALLOW_FETCH=str(int(args.public)), XYZ_ALLOW_INDEX='0',
               XYZ_TOOLS='full', XYZ_JOB_DIR=str(root/'jobs'))
    settings = root/'trial.toml'
    renderer = ''
    if args.public:
        worker = start_server(stack, 8090, Worker)
        worker.title = 'Example Domain'
        worker.events = []
        worker.completions = worker.sessions = 0
        env.update(XYZ_RENDER='auto', XYZ_RENDER_URL=args.capture,
                   XYZ_RENDER_PREFIXES=JS, XYZ_BROWSER_URL=args.capture,
                   XYZ_SCREENSHOT_URL=args.capture, XYZ_EXTRACTOR_URL=HOST,
                   XYZ_JOB_WEBHOOK_URL=HOOK)
        renderer = 'page_renderer_command=' + json.dumps(['/usr/bin/python3', str(args.renderer.resolve())])
    settings.write_text(f'''[server]
base_url="{entry.geturl()}"
[search]
local_index_path={json.dumps(str(args.index.resolve()))}
wikipedia_index_path=""
page_renderer_fallback="none"
{renderer}
[research]
enabled={str(args.public).lower()}
base_url="{HOST}/v1"
api_key="fixture-only"
model="fixture-only"
[mcp]
http=true
auth_token="{operator}"
[[mcp.agents]]
name="compat"
token="{compat}"
fetch={str(args.public).lower()}
tools=["search","scrape_page","map_site"]
[[mcp.agents]]
name="observer"
token="{observer}"
fetch={str(args.public).lower()}
tools=["search","read_page","browser_create","interact","browser_close"]
''')

    def launch(argv, addr, process_env, log=subprocess.DEVNULL):
        p = subprocess.Popen(argv, cwd=root, env=process_env, stdout=subprocess.DEVNULL, stderr=log)
        stack.callback(stop, p)
        ready(p, addr)
        return p

    binary = args.binary.resolve()
    server_args = [binary, 'serve', '--profile', 'clean', '--bind', '127.0.0.1',
                   '--port', str(main.port), '--config']
    gateway_args = [args.edge.resolve(), '-listen', entry.netloc,
                    '-legacy', 'http://127.0.0.1:' + str(old.server_port),
                    '-xyz', main.geturl(), '-token-file', root/'cred', '-stage-file', stage]
    (root/'cred').touch(mode=0o600)
    result = {}
    if not args.public:
        role_config = root/'roles.toml'
        roles = role_settings(role_config, entry.netloc, args.index)
        (root/'cred').write_text(roles['compat']['token'])
        primary = launch([*server_args, role_config], main, dict(env, XYZ_ALLOW_FETCH='1'))
        with (root/'role-operations').open('wb') as log:
            gateway = launch([*gateway_args, '-disable-legacy'], entry, {}, log)
            checks = exercise_roles(entry.port, roles)
            stop(gateway)
        stop(primary)
        n = len(roles)
        expected_roles = Counter({('xyzsearch', 'mcp', 200, 'native'): 4*n,
                                  ('xyzsearch', 'mcp', 202, 'native'): 2*n,
                                  ('xyzsearch', 'mcp', 401, 'native'): n*(n-1),
                                  ('none', 'mcp', 403, 'blocked'): n})
        seen = verify_operations((root/'role-operations').read_text().splitlines(), expected_roles)
        assert Legacy.attempts == Legacy.submissions == 0
        result['role_rehearsal'] = dict(checks, successful_mcp=seen['mcp'],
                                        legacy_attempts=Legacy.attempts, legacy_posts=Legacy.submissions)

    (root/'cred').write_text(compat)
    primary = launch([*server_args, settings], main, env)
    gateway = launch(gateway_args, entry, {}, out)

    expected = Counter()

    def post(path, body, status=200, backend='xyzsearch', token='fc-trial', extra=None,
             reason='translated'):
        conn = HTTPConnection(entry.hostname, entry.port, timeout=40)
        try:
            # Reproduce the headers supplied by Serve inside a disposable loopback listener.
            headers = {'X-Forwarded-For':'100.64.0.77', 'Tailscale-User-Login':'trial',
                       'Authorization':'Bearer ' + token,'Content-Type':'application/json'}
            headers.update(extra or {})
            conn.request('POST', path, json.dumps(body), headers)
            r = conn.getresponse()
            data = r.read()
            if r.status != status or r.getheader('X-XYZSearch-Backend') != backend:
                raise RuntimeError((path, r.status, status, backend))
            action = 'scrape_v1' if path == '/v1/scrape' else path.rsplit('/', 1)[1]
            expected[backend or 'none', action, status, reason] += 1
            if status == 403:
                assert r.headers.get_content_type() == 'application/json'
            return json.loads(data) if status in (200, 403) else None
        finally:
            conn.close()

    def local_urls(reply):
        assert reply['success'] is True and reply['fallbackUsed'] is False
        return [hit['url'] for hit in reply['data']['web']]

    query = dict(query='Python tutorial', limit=2)
    assert post('/v2/search', query, backend='firecrawl', reason='rollout_stage')['success']
    stage.write_text('live')
    assert len(post('/v2/search', query)['data']['web']) == 2
    started = time.monotonic()
    stage.write_text('legacy')
    assert post('/v2/search', query, backend='firecrawl', reason='rollout_stage')['success']
    rollback_ms = round(1000*(time.monotonic()-started), 3)
    assert rollback_ms <= 300000
    stage.write_text('live')
    assert len(post('/v2/search', query)['data']['web']) == 2
    stop(gateway)
    assert Legacy.attempts == Legacy.submissions == 2 and Legacy.leaks == 0
    # Force the same address to fail closed and retain a socket that detects
    # even a connect() without a request body.
    gateway = launch([*gateway_args, '-disable-legacy'], entry, {}, out)
    urls = local_urls(post('/v2/search', query))
    assert len(urls) == 2
    assert local_urls(post('/v2/search', dict(query, mode='local'), token=operator, reason='native')) == urls
    for sources, auth in [
        ([{'type': 'web'}, {'type': 'alexandria'}], {}),
        (['web', 'alexandria'], dict(token=operator, reason='native')),
    ]:
        denied = post('/v2/search', dict(query, sources=sources, domainTools=True), 403, **auth)
        assert denied['success'] is False and denied['error'] == 'Exchange is not enabled for this team.'
        retry = post('/v2/search', dict(query, sources=sources[:1], domainTools=False), **auth)
        assert local_urls(retry) == urls
    post('/v2/search', dict(query, unsupported=True), 422, None, reason='unknown_field')
    post('/v2/crawl', {'url': EXAMPLE}, 409, None, reason='legacy_only')
    post('/v2/search', query, 508, None, reason='cycle', extra={'X-XYZSearch-Firecrawl':'1'})
    post('/v2/scrape', {'url':'http://127.0.0.1/'}, 422)
    if args.public:
        scrape = dict(url=EXAMPLE, formats=['markdown'])
        for path in ['/v2/scrape','/v1/scrape']:
            assert 'documentation examples' in post(path, scrape)['data']['markdown'].lower()
        assert len(post('/v2/map', dict(url=BOOKS, limit=3))['links']) == 3
        sdk = client(entry.geturl(), operator)
        assert 'Albert Einstein' in sdk.scrape(JS, formats=['markdown'], max_age=0, timeout=15000).markdown
        for kind in ('crawl', 'batch'):
            checks = {}
            assert job(sdk, entry.geturl(), kind, checks) and checks['job_url_matches_entry']
        posted = sdk.start_crawl(EXAMPLE, limit=1, webhook=HOOK)
        batch = sdk.start_batch_scrape([EXAMPLE], formats=['markdown'], webhook=HOOK)
        for _ in range(2):
            assert wait(sdk.get_crawl_status, posted.id).completed == 1
            assert wait(sdk.get_batch_scrape_status, batch.id).completed == 1
        schema = dict(type='object', properties={'title':{'type':'string'}}, required=['title'])
        data = post('/v2/extract', dict(urls=[EXAMPLE], prompt='Read the title', schema=schema,
                                       webhook=HOOK), token=operator, reason='native')
        assert data['data'] == {'title': worker.title} and data['notificationDelivered']
        with patch.dict(os.environ, XYZ_MCP_TOKEN=operator, XYZ_READER=observer, XYZ_BASE=entry.geturl()):
            session_checks(named=True, webhook=HOOK)
        assert len({item['id'] for item in worker.events}) == 4
        assert sorted(item['type'] for item in worker.events) == [
            'agent.completed', 'batch_scrape.completed', 'crawl.completed', 'extract.completed']
        assert worker.sessions == 0
    stop(primary)
    post('/v2/search', query, 503, None, reason='not_ready')
    post('/v2/search', {**query, 'mode':'local'}, 502)
    started = time.monotonic()
    launch([*server_args, settings], main, env)
    assert len(post('/v2/search', query)['data']['web']) == 2
    restore_ms = round(1000*(time.monotonic()-started), 3)
    stop(gateway)
    assert restore_ms <= 300000 and Legacy.attempts == 2 and Legacy.submissions == 2 and not Legacy.leaks
    seen = verify_operations((root/'operations').read_text().splitlines(), expected, public=args.public)
    assert seen['search'] == 7
    if args.public:
        assert seen['crawl'] == seen['batch'] == 2
        assert seen['agent'] == seen['extract'] == 1 and seen['mcp'] >= 5
    return dict(result, public=args.public, legacy_trial_posts=Legacy.submissions,
                isolation_attempts=Legacy.attempts-2, credential_leaks=Legacy.leaks,
                rollback_ms=rollback_ms, restore_ms=restore_ms, successful_routes=dict(seen))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--edge', type=Path, required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--index', type=Path, required=True, help='disposable v4 copy with Python manuals')
    parser.add_argument('--public', action='store_true', help='allow fixed sample URLs and trial capture')
    parser.add_argument('--capture', type=origin, help='disposable 5500 ms session TTL worker')
    parser.add_argument('--renderer', type=Path, default=Path('deploy/render.py'))
    args = parser.parse_args()
    if not __debug__ or version('firecrawl-py') != '4.63.0':
        parser.error('use SDK 4.63.0 and keep assertions enabled')
    if args.public:
        if (not args.capture or args.capture.hostname != '127.0.0.1' or not args.capture.port
                or args.capture.scheme != 'http' or not args.renderer.is_file()):
            parser.error('requires a disposable loopback capture service and renderer')
        args.capture = args.capture.geturl().rstrip('/')
    os.environ['NO_PROXY'] = os.environ['no_proxy'] = '127.0.0.1'
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        print(json.dumps(rehearsal(args, Path(tmp), stack), sort_keys=True))


if __name__ == '__main__':
    try:
        main()
    except Exception as failure:
        import traceback
        # Redact all SDK payloads and addresses, even in exception strings.
        lines = [frame.lineno for frame in traceback.extract_tb(failure.__traceback__)
                 if frame.filename == __file__]
        print('Trial failed', type(failure).__name__, lines, file=sys.stderr)
        raise SystemExit(1)
