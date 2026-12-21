"""Run five live search clients while a disposable generation changes and rolls back."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import math
import os
from pathlib import Path
import shutil
import tempfile
from threading import Event
import time

from compare_firecrawl import request
import index_release as releases
from index_update import command
import quality_gate


def sample(lookup, stop):
    rows = []
    while not stop.is_set():
        start = time.monotonic()
        generation = lookup()
        rows.append((start, generation, 1000*(time.monotonic() - start)))
        stop.wait(.01)
    return rows


def summarize(rows):
    ms = sorted(x[2] for x in rows)
    return dict(searches=len(ms), p95_ms=round(ms[math.ceil(.95*len(ms))-1], 3))


def exercise(args, work):
    binary = str(args.binary.resolve())
    indexer = str(args.binary.resolve().with_name('rustxng-index'))
    store = work / 'release'
    common = ['--indexer', indexer, '--binary', binary, '--store', str(store)]
    original = args.candidate / 'index'
    count = command(indexer, original, 'verify')['num_docs']
    expected = {}
    candidates = {}
    for name in ('a', 'b'):
        folder = work / name
        folder.mkdir()
        index = folder / 'index'
        command(indexer, original, 'backup', index)
        (index / 'backup-manifest.json').unlink()
        shutil.copyfile(args.candidate / 'sources.json', folder / 'sources.json')
        paths = [f'https://example.org/check/{name}/{i}' for i in (1, 2)]
        expected[frozenset(paths)] = name
        for url in paths:
            command(indexer, index, 'upsert-url', url, '--title', 'xyzgenerationprobe',
                    '--body', 'xyzgenerationprobe', '--lang', 'en')
        candidates[name] = ['publish', *common, '--candidate', str(folder),
                            '--expected-docs', str(count+2)]
    first = releases.execute([*candidates['a'], '--bootstrap'])['active']
    jobs = work / 'jobs'
    jobs.mkdir()
    job = 'a' * 32
    checkpoint = jobs / job
    checkpoint.mkdir()
    state = json.dumps(dict(owner='', frontier=[], seen=[], depth=0, limit=2, paths=[], index=False,
                            progress=dict(job_id=job, status='running', processed=1, indexed=0,
                                          errors=0, message='')))
    (checkpoint / 'state').write_text(state)
    (checkpoint / '0').write_text(json.dumps(dict(url='https://example.org/', markdown='test', status='ok')))

    with releases.isolated(binary, store, jobs, args.public_job) as (server, token, child):
        live = ['--pid', str(child.pid), '--origin', server.geturl()]

        def lookup():
            code, result = request(server, token, '/v2/search',
                                   dict(query='xyzgenerationprobe', mode='local', limit=10), 5)
            if code != 200 or result.get('fallbackUsed') is not False or result.get('success') is not True:
                raise ValueError('search failed or switched to external')
            hits = result['data']['web']
            values = frozenset(hit['url'] for hit in hits)
            if len(hits) != 2 or values not in expected:
                raise ValueError('missing, duplicate or mixed hits')
            return expected[values]

        def job_visible():
            code, result = request(server, token, '/v2/crawl/' + job, None, 5)
            if code != 200 or result['completed'] != 1 or (checkpoint / 'state').read_text() != state:
                raise ValueError('running job checkpoint changed')

        releases.wait_ready(server, first)
        job_visible()
        if lookup() != 'a':
            raise ValueError('initial generation mismatch')
        stop = Event()
        with ThreadPoolExecutor(max_workers=5) as pool:
            workers = [pool.submit(sample, lookup, stop) for _ in range(5)]
            try:
                time.sleep(.5)
                if args.public_job:
                    code, started = request(server, token, '/v2/crawl',
                                            dict(url='https://example.org/', limit=1, maxDiscoveryDepth=0), 5)
                    if code != 200:
                        raise ValueError('public job refused')
                begin = time.monotonic()
                second = releases.execute([*candidates['b'], *live])['active']
                end = time.monotonic()
                if second == first or lookup() != 'b':
                    raise ValueError('activation failed')
                job_visible()
                time.sleep(.5)
                undo = time.monotonic()
                rolled = releases.execute(['rollback', *common, *live])
                restored = time.monotonic()
                if rolled['active'] != first or lookup() != 'a':
                    raise ValueError('rollback failed')
                time.sleep(.5)
            finally:
                stop.set()
        rows = [r for group in workers for r in group.result()]
        phases = {}
        for name, start, finish, expected_id in [
                ('before', 0, begin, 'a'), ('publication', begin, end, None),
                ('after', end, undo, 'b'), ('rollback', undo, restored, None),
                ('restored', restored, math.inf, 'a')]:
            subset = [r for r in rows if start <= r[0] < finish]
            if not subset or (expected_id and any(r[1] != expected_id for r in subset)):
                raise ValueError(f'inconsistent {name} results')
            phases[name] = summarize(subset)
        job_visible()
        if args.public_job:
            for _ in range(60):
                code, response = request(server, token, '/v2/crawl/' + started['id'], None, 5)
                if code != 200 or response.get('status') == 'failed':
                    raise ValueError('public job failed')
                if response['status'] == 'completed' and response['completed'] == 1:
                    break
                time.sleep(.25)
            else:
                raise ValueError('public job missing or incomplete')
        baseline = releases.checked(argparse.Namespace(store=store, indexer=indexer), first)
        result = quality_gate.run(server, token, baseline)
        if not quality_gate.validate_report(result) or result['changes']:
            raise ValueError('post-rollback rank mismatch')
    # The other generation is still valid. Corrupt only this disposable copy.
    (store / 'generations' / first / 'quality.json').write_text('{}')
    restart = time.monotonic()
    with releases.isolated(binary, store, jobs) as (server, token, _):
        releases.wait_ready(server, second)
        if lookup() != 'b':
            raise ValueError('damaged generation was not recovered')
        recovered = time.monotonic()
    return dict(concurrency=5, phases=phases, documents=count+2, public_job=args.public_job,
                searches=len(rows), rank_changes=len(result['changes']), measured=result['measured'],
                publication_ms=round(1000*(end-begin),3), rollback_ms=round(1000*(restored-undo),3),
                recovery_ms=round(1000*(recovered-restart),3))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--candidate', required=True, type=Path)
    parser.add_argument('--public-job', action='store_true', help='also crawl example.org once')
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp:
        print(json.dumps(exercise(parser.parse_args(), Path(tmp)), indent=2))
