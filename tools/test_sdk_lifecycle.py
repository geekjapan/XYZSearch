"""Private SDK integration driver. Run via cargo test --test sdk_lifecycle."""
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic, sleep
import os
import subprocess
import sys

from firecrawl import Firecrawl
from firecrawl.v2.types import PaginationConfig
from firecrawl.v2.utils.error_handler import FirecrawlError
import requests


@contextmanager
def fixture(binary, root, ttl=None, extra=None):
    ports = root / 'ports'
    ports.unlink(missing_ok=True)
    env = dict(HOME=str(root), PATH=os.environ['PATH'], XYZ_ALLOW_FETCH='1',
               XYZ_JOB_DIR=str(root / 'jobs'), XYZ_SDK_TEST_PORTS=str(ports),
               XYZ_TOOLS='full', RUST_LOG='error')
    env.update(extra or {})
    if ttl is not None:
        env['XYZ_JOB_TTL_SECONDS'] = str(ttl)
    server = subprocess.Popen([binary, '--ignored', '--exact', 'sdk_fixture'], env=env, cwd=root,
                              stdout=subprocess.DEVNULL)
    try:
        for _ in range(250):
            if server.poll() is not None:
                raise RuntimeError('SDK fixture stopped')
            if ports.exists() and len(ports.read_text().split()) == 2:
                break
            sleep(.02)
        api, origin = ports.read_text().split()
        url = 'http://127.0.0.1:' + api
        client = Firecrawl(api_key='xyz_sdk_fixture', api_url=url, max_retries=1)
        yield client, url, 'http://example.org:' + origin + '/'
    finally:
        server.terminate()
        server.wait(timeout=10)


def wait(get, job_id):
    started = monotonic()
    while monotonic() - started < 45:
        page = get(job_id)
        if page.status != 'scraping':
            return page
        sleep(.25)
    raise TimeoutError('neither completed nor cancelled')


def denied(call, code):
    try:
        call()
    except FirecrawlError as error:
        assert error.status_code == code, error.status_code
        return
    raise AssertionError('unexpected access to a restricted job')


def run(binary, root):
    with fixture(binary, root) as (client, api, site):
        second = Firecrawl(api_key='xyz_second_fixture', api_url=api, max_retries=1)
        expected = {site, *(f'{site}chapter/{n}' for n in range(1, 12))}
        start = monotonic()
        crawl = client.start_crawl(site, limit=12, max_discovery_depth=1,
                                   scrape_options={'formats': ['markdown']})
        assert crawl.url == f'{api}/v2/crawl/{crawl.id}'
        done = wait(client.get_crawl_status, crawl.id)
        assert done.status == 'completed' and done.total == done.completed == len(done.data) == 12
        assert {doc.metadata.source_url for doc in done.data} == expected
        assert all(doc.markdown for doc in done.data)
        page = client.get_crawl_status(crawl.id, pagination_config=PaginationConfig(auto_paginate=False))
        assert len(page.data) == 10 and page.next == crawl.url + '?skip=10&limit=10'
        rest = client.get_crawl_status_page(page.next)
        assert len(rest.data) == 2 and not rest.next
        assert [doc.metadata.source_url for doc in page.data + rest.data] == [
            doc.metadata.source_url for doc in done.data]
        print(f'Crawl: 10+2, no duplicates, {(monotonic()-start)*1000:.1f} ms')
        denied(lambda: second.get_crawl_status(crawl.id), 422)
        denied(lambda: second.cancel_crawl(crawl.id), 422)
        assert not client.cancel_crawl(crawl.id)
        pending = client.start_crawl(site, limit=12)
        assert client.cancel_crawl(pending.id)
        assert wait(client.get_crawl_status, pending.id).status == 'cancelled'
        denied(lambda: client.start_crawl(site, ignore_robots_txt=True), 422)
        batch = client.start_batch_scrape([site, site + 'missing', site + 'chapter/2', site],
                                          formats=['markdown'])
        assert batch.url == f'{api}/v2/batch/scrape/{batch.id}'
        partial = wait(client.get_batch_scrape_status, batch.id)
        assert partial.status == 'completed' and partial.total == len(partial.data) == 3
        assert partial.completed == 2 and sum(bool(d.metadata.error) for d in partial.data) == 1
        denied(lambda: second.get_batch_scrape_status(batch.id), 422)
        canceled = client.start_batch_scrape([site + 'slow/' + str(i) for i in range(10)])
        assert client.cancel_batch_scrape(canceled.id)
        stopped = wait(client.get_batch_scrape_status, canceled.id)
        assert stopped.status == 'cancelled' and stopped.total < 10
        print('Batch: one explicit error, owner isolation and cancellation OK')
    with fixture(binary, root, ttl=2) as (client, api, site):
        assert len(client.get_crawl_status(crawl.id).data) == 12
        assert len(client.get_batch_scrape_status(batch.id).data) == 3
        print('Recovered SDK results after process restart OK')
        fresh = client.start_crawl(site, limit=1)
        result = wait(client.get_crawl_status, fresh.id)
        assert result.expires_at and result.expires_at.year < 9999
        sleep(2.1)
        denied(lambda: client.get_crawl_status(fresh.id), 410)
        denied(lambda: client.cancel_crawl(fresh.id), 410)
        second = Firecrawl(api_key='xyz_second_fixture', api_url=api, max_retries=1)
        denied(lambda: second.get_crawl_status(fresh.id), 422)
        for name, args in [('get_job_results', {'cursor': 0}), ('resume_job', {})]:
            answer = requests.post(f'{api}/api/v1/tools/{name}',
                                   json=dict(job_id=fresh.id, **args),
                                   headers={'Authorization': 'Bearer xyz_sdk_fixture'}, timeout=3)
            assert answer.status_code == 422
        print('Expiry enforced through SDK, REST and MCP tools')
    with fixture(binary, root) as (client, api, site):
        denied(lambda: client.get_crawl_status(fresh.id), 410)
        assert client.get_crawl_status(crawl.id).total == 12


if __name__ == '__main__':
    from test_sdk_completion import exercise
    binary = str(Path(sys.argv[1]).resolve())
    exercise(binary)
    with TemporaryDirectory() as folder:
        run(binary, Path(folder))
