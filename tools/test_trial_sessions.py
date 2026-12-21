"""Bounded public demos on a trial instance with a 5500-ms capture session TTL."""
import os
import time
import requests

from compare_firecrawl import BOOKS, EXAMPLE
from compare_sdk_trial import local
from mcp_http import mcp_client


def run(*, named=False, webhook=None):
    base = local('XYZ_BASE')
    token, other = os.environ['XYZ_MCP_TOKEN'], os.environ['XYZ_READER']
    http = requests.Session()
    http.trust_env = False

    def v2(path, body=None, *, key=token, code=200):
        response = http.request('POST' if body is not None else 'DELETE', base + '/v2/' + path,
                                headers={'Authorization': 'Bearer ' + key}, json=body,
                                allow_redirects=False, timeout=45)
        if response.status_code != code:
            raise RuntimeError((path.split('/')[0], response.status_code, code))
        return response.json()

    session = v2('browser', {'url': BOOKS})['id']
    route = 'interact/' + session
    try:
        v2(route + '/execute', dict(actions=[]), key=other, code=422)
        v2(route, key=other, code=422)
        page = v2(route + '/execute', dict(actions=[dict(type='click', selector='li.next a')]))
        assert page['data']['url'].endswith('/page-2.html')
        assert 'In Her Wake' in v2(route + '/execute', dict(actions=[]))['output']
    finally:
        v2(route)
    v2(route + '/execute', dict(actions=[]), code=422)
    print('Browser + Interact ownership, continuity and close OK')
    stale = v2('interact', {'url': EXAMPLE})['id']
    time.sleep(6)
    v2('browser/' + stale + '/execute', dict(actions=[]), code=422)
    print('Browser expiry OK')
    agent = {'urls':[EXAMPLE], 'prompt':'Give the title of this page with the exact quote. Finish immediately.', 'maxSteps':1}
    if webhook:
        agent['webhook'] = webhook
    response = v2('agent', agent)
    assert response['data']['status'] == 'completed' and 'Example Domain' in response['data']['answer']
    print('Agent quoted title OK')
    if named:
        call = mcp_client(base + '/agents/observer', other,
                          required={'search', 'read_page', 'browser_create', 'interact', 'browser_close'})
    else:
        call = mcp_client(base, token)
    assert call('search', query='Python tutorial', mode='local')['results']
    read = call('read_page', url=EXAMPLE)
    assert 'documentation examples' in str(read).lower()
    browser = call('browser_create', url=BOOKS)
    sid = browser['session_id']
    try:
        page = call('interact', session_id=sid, actions=[
            {'type':'click','selector':'li.next a'}, {'type':'wait','selector':'li.previous a'}])
        assert 'In Her Wake' in page['markdown']
    finally:
        call('browser_close', session_id=sid)
    print('One MCP session from local search to read, click, wait, close OK')


if __name__ == '__main__':
    try:
        run()
    except Exception as error:
        import traceback
        frames = traceback.extract_tb(error.__traceback__)
        # Never emit an URL, SDK exception payload, ID, HTML or API key.
        print('Failed', type(error).__name__, 'at', [f.lineno for f in frames if f.filename == __file__])
        if isinstance(error, RuntimeError) and isinstance(error.args[0], tuple):
            print('Operation, actual status and expected status', error.args[0])
        raise SystemExit(1)
