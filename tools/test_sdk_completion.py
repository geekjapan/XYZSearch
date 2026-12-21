"""Use local-only model, schema, browser and event fixtures behind the SDK."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic, sleep

from test_sdk_lifecycle import fixture, wait, denied
import requests


HOST = 'http://127.0.0.1:8090'
HOOK = HOST + '/completion'


class Worker(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        title = getattr(self.server, 'title', 'Manual')
        if self.path == '/completion':
            assert self.headers.get('Authorization') is None
            assert set(request) == {'id', 'type', 'success'}
            assert self.headers['Idempotency-Key'] == request['id'] + ':' + request['type']
            assert request['success']
            self.server.events.append(request)
            answer = {}
        elif self.path == '/validate':
            answer = {'valid': 'data' not in request or request['data'] == {'title':title}}
        elif self.path == '/v1/chat/completions':
            self.server.completions += 1
            answer = {'choices':[{'message':{'role':'assistant','content':json.dumps({'title':title})}}]}
        elif self.path == '/session/create':
            self.server.sessions += 1
            answer = dict(id='4' * 32, url=request['url'], title='Manual',
                          html='<title>Manual</title><article>Manual details</article>')
        elif self.path == '/session/close':
            answer = {'closed': True}
        else:
            self.send_error(400)
            return
        body = json.dumps(answer).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def exercise(binary):
    with TemporaryDirectory() as folder, HTTPServer(('127.0.0.1', 8090), Worker) as worker:
        worker.completions = worker.sessions = 0
        worker.events = []
        Thread(target=worker.serve_forever, daemon=True).start()
        try:
            settings = dict(XYZ_SDK_MODEL='1', XYZ_EXTRACTOR_URL=HOST, XYZ_JOB_WEBHOOK_URL=HOOK,
                            XYZ_BROWSER_URL=HOST)
            with fixture(binary, Path(folder), extra=settings) as (client, base, site):
                schema = dict(type='object', properties={'title':{'type':'string'}}, required=['title'])
                data = client.extract([site], schema=schema, prompt='Read the title')
                assert data.status == 'completed' and data.data == {'title':'Manual'}
                assert data.sources == {'urls':[site]}
                from firecrawl import Firecrawl
                wrapped = Firecrawl(api_key='xyz_sdk_fixture', api_url=base, max_retries=1,
                                    origin='python-sdk.test-wrapper@4.63.0')
                assert wrapped.extract([site], schema=schema,
                                       prompt='Read the title').sources == {'urls':[site]}
                headers = {'Authorization':'Bearer xyz_sdk_fixture'}
                legacy = requests.post(base + '/v2/extract', json={'schema':schema, 'urls':[site],
                                        'prompt':'Read the title', 'webhook':HOOK},
                                        headers=headers, timeout=5).json()
                assert legacy['sources'] == [site]
                title = 'Give the title of this page with the exact quote. Finish immediately.'
                agent = client.agent(urls=[site], prompt=title, webhook=HOOK)
                assert agent.status == 'completed' and agent.data['answer'] == 'Manual'
                print('Extract and Agent support legacy and typed SDK completion')
                denied(lambda: client.start_crawl(site, webhook=HOST+'/unknown'), 422)
                for auth, hook, expected in [
                    ('xyz_second_fixture', HOOK, 403),
                    ('xyz_sdk_fixture', {'url':HOOK, 'events':['page']}, 422),
                    ('xyz_sdk_fixture', {'url':HOOK, 'headers':{'Cookie':'fixture'}}, 422),
                ]:
                    refused = requests.post(base + '/v2/crawl',
                                            json={'url':site, 'limit':1, 'webhook':hook},
                                            headers={'Authorization':'Bearer ' + auth}, timeout=5)
                    assert refused.status_code == expected, refused.status_code
                    assert HOOK not in refused.text
                crawl = client.start_crawl(site, limit=1, webhook=HOOK)
                batch = client.start_batch_scrape([site], webhook=HOOK, formats=['markdown'])
                for _ in range(2):
                    assert wait(client.get_crawl_status, crawl.id).completed == 1
                    assert wait(client.get_batch_scrape_status, batch.id).completed == 1
                deadline = monotonic() + 3
                while len(worker.events) < 4 and monotonic() < deadline:
                    sleep(.05)
                assert sorted(row['type'] for row in worker.events) == [
                    'agent.completed', 'batch_scrape.completed', 'crawl.completed', 'extract.completed']
                assert len({row['id'] for row in worker.events}) == 4
                assert worker.completions == 3 and worker.sessions == 1
                print('Four distinct completion events, no repeats on status requests')
        finally:
            worker.shutdown()
