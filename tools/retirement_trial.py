"""Check a disposable gateway against its issued requests and migration grants."""
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys

from retirement import parse_operation
from test_mcp_interop import HttpClient, initialize_request, notification, parse_rpc_body, request

PUBLIC_SDK_AND_SESSION_REQUESTS = Counter({
    ('xyzsearch', 'scrape', 200, 'native'): 1,
    ('xyzsearch', 'crawl', 200, 'native'): 2,
    ('xyzsearch', 'batch', 200, 'native'): 2,
    ('xyzsearch', 'browser', 200, 'native'): 1,
    ('xyzsearch', 'interact', 200, 'native'): 1,
    ('xyzsearch', 'interact_execute', 200, 'native'): 2,
    ('xyzsearch', 'interact_execute', 422, 'native'): 2,
    ('xyzsearch', 'interact_close', 200, 'native'): 1,
    ('xyzsearch', 'interact_close', 422, 'native'): 1,
    ('xyzsearch', 'browser_execute', 422, 'native'): 1,
    ('xyzsearch', 'agent', 200, 'native'): 1,
    ('xyzsearch', 'mcp', 200, 'native'): 7,
    ('xyzsearch', 'mcp', 202, 'native'): 1,
})


def role_settings(settings, authority, index):
    import tomllib

    template = Path(__file__).resolve().parents[1]/'deploy/cutover/init_settings.py'
    subprocess.run([sys.executable, '-IB', template, settings, authority], check=True,
                   cwd=settings.parent, env={}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    text = settings.read_text()
    agents = tomllib.loads(text)['mcp']['agents']
    roles = {a['name']: a for a in agents}
    assert len(agents) == 3 and roles.keys() == {'reader', 'compat', 'agent'}
    for name, role in roles.items():
        assert role['fetch'] is (name != 'reader') and role.get('index', False) is False
    settings.write_text(f'''[search]
mode="local_only"
local_index_path={json.dumps(str(index.resolve()))}
wikipedia_index_path=""
page_renderer_command=[]
page_renderer_fallback="none"
''' + text[text.index('[mcp]'):])
    return roles


def verify_grants(role, tools, caps):
    expected = sorted([*role['tools'], 'get_capabilities'])
    if (sorted(t['name'] for t in tools) != expected or sorted(caps['tools']) != expected
            or caps['direct_fetch'] is not role['fetch'] or caps['index_write'] is not False):
        raise ValueError('MCP permissions differ from the cutover template')


def _mcp(client, message, status=200, *, method='POST'):
    code, headers, body = client.post(message, method=method, body='' if method == 'DELETE' else None)
    backend = None if status == 403 else 'xyzsearch'
    if code != status or headers.get('x-xyzsearch-backend') != backend:
        raise ValueError('unexpected MCP response')
    if code == 200:
        reply = parse_rpc_body(headers, body)
        assert reply['id'] == message['id'] and 'error' not in reply and not reply['result'].get('isError')
        return reply['result']


def exercise_roles(port, roles):
    counts = Counter()
    query = dict(query='Python tutorial', mode='local_only', limit=2)
    credentials = {name: role['token'] for name, role in roles.items()}
    credentials[None] = None
    for name, role in roles.items():
        for owner, token in credentials.items():
            client = HttpClient('127.0.0.1', port, f'/agents/{name}/mcp', token)
            try:
                if owner != name:
                    _mcp(client, initialize_request(), 403 if owner is None else 401)
                    assert not client.session_id
                    counts['anonymous_denied' if owner is None else 'wrong_role_denied'] += 1
                    continue
                _mcp(client, initialize_request())
                assert client.session_id
                _mcp(client, notification('notifications/initialized'), 202)
                listing = _mcp(client, request(2, 'tools/list'))
                caps = _mcp(client, request(3, 'tools/call', dict(name='get_capabilities', arguments={})))
                verify_grants(role, listing['tools'], caps['structuredContent'])
                counts['roles'] += 1
                response = _mcp(client, request(4, 'tools/call', dict(name='search', arguments=query)))
                data = response['structuredContent']
                assert data['query'] == query['query'] and data['search_mode'] == 'local_only'
                assert data['fallback_used'] is False and len(data['results']) == 2
                assert all(hit['source_family'] == 'local' for hit in data['results'])
                counts['local_searches'] += 1
            finally:
                if client.session_id:
                    _mcp(client, None, 202, method='DELETE')
                    counts['sessions_closed'] += 1
    return dict(counts)


def verify_operations(lines, expected, *, public=False):
    observed = Counter()
    successes = Counter()
    for line in lines:
        backend, action, status, _, reason = parse_operation(line)
        observed[backend, action, status, reason] += 1
        if backend == 'xyzsearch' and 200 <= status < 300:
            successes[action] += 1
    if public:
        expected = expected + PUBLIC_SDK_AND_SESSION_REQUESTS
        for action in ('crawl_status', 'batch_status'):
            if observed.pop(('xyzsearch', action, 200, 'native'), 0) < 3:
                raise ValueError('missing successful job status polls')
    if observed != expected:
        raise ValueError('gateway operations differ from trial requests')
    return successes
