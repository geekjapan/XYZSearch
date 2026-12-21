"""Exercise a disposable primary, search-only replica and edge using loopback only."""
import argparse
from contextlib import ExitStack
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
from threading import Thread
import time

from compare_firecrawl import origin
import index_release as releases
import index_standby as standby
from index_update import command
import quality_gate


def endpoint():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return origin('http://127.0.0.1:' + str(sock.getsockname()[1]))


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(timeout=10)


def probe(edge, token, path='/v2/search', code=200, backend=None):
    start = time.monotonic()
    client = HTTPConnection(edge.hostname, edge.port, timeout=10)
    try:
        client.request('POST', path, json.dumps(dict(query='Python', mode='local')),
                       {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        response = client.getresponse()
        body = response.read()
        if response.status != code or (backend and response.getheader('X-XYZSearch-Backend') != backend):
            raise ValueError(f'unexpected status {response.status} or route')
        if code == 200:
            data = json.loads(body)
            if data.get('fallbackUsed') is not False or not data['data']['web']:
                raise ValueError('local response not confirmed')
    finally:
        client.close()
    return round((time.monotonic()-start)*1000, 3)


def exercise(args, work, stack):
    primary, replica, edge = endpoint(), endpoint(), endpoint()
    source, target, bundle = work / 'primary', work / 'replica', work / 'bundle'
    binary = args.binary.resolve()
    indexer = str(binary.with_name('rustxng-index'))
    documents = command(indexer, args.candidate / 'index', 'verify')['num_docs']
    stamp = releases.execute(['publish', '--store', str(source), '--bootstrap', '--binary', str(binary),
                              '--indexer', indexer, '--candidate', str(args.candidate),
                              '--expected-docs', str(documents)])['active']
    reader = 'xyz_' + secrets.token_hex(32)
    (work / 'token').write_text(reader)
    (work / 'stage').write_text('live')
    config = work / 'primary.toml'
    config.write_text('[search]\nlocal_index_path=' + json.dumps(str(source)) +
                      '\nwikipedia_index_path=""\n[mcp]\nauth_token="xyz_' + secrets.token_hex(32)
                      + '"\n[[mcp.agents]]\nname="reader"\ntoken="' + reader
                      + '"\ntools=["search"]\nfetch=false\n')

    def spawn(argv, env):
        child = subprocess.Popen(argv, cwd=work, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                 env=dict(PATH=os.environ['PATH'], HOME=str(work), RUST_LOG='error', **env))
        stack.callback(stop, child)
        return child

    def serve(where, settings):
        process = spawn([binary, 'serve', '--profile', 'clean', '--bind', '127.0.0.1', '--port',
                         str(where.port), '--config', settings],
                        dict(XYZ_TOOLS='full', XYZ_JOB_DIR=str(work / f'jobs-{where.port}'),
                             XYZ_ALLOW_INDEX='0', XYZ_ALLOW_FETCH='0'))
        releases.wait_ready(where, stamp, process)
        return process

    main = serve(primary, config)
    standby.execute(['init', '--target', str(target)])
    start = time.monotonic()
    exported = standby.execute(['export', '--source', str(source), '--settings', str(config),
                                '--reader', 'reader', '--origin', primary.geturl(),
                                '--bundle', str(bundle), '--indexer', indexer])
    sync = ['sync', '--bundle', str(bundle), '--indexer', indexer, '--target', str(target),
            '--expect', exported['grants_sha256']]
    if standby.execute(sync)['active'] != stamp:
        raise ValueError('replica generation mismatch')
    sync_ms = round((time.monotonic()-start)*1000, 3)
    peer = serve(replica, target / 'reader.toml')

    class Legacy(BaseHTTPRequestHandler):
        calls = 0

        def handle(self):
            Legacy.calls += 1

    old = HTTPServer(('127.0.0.1', 0), Legacy)
    Thread(target=old.serve_forever, daemon=True).start()
    stack.callback(old.server_close)
    stack.callback(old.shutdown)
    gateway = spawn([args.edge.resolve(), '-listen', edge.netloc, '-xyz', primary.geturl(),
                     '-legacy', f'http://127.0.0.1:{old.server_port}', '-token-file', work / 'token',
                     '-stage-file', work / 'stage', '-standby', replica.geturl(),
                     '-standby-token-file', target / 'reader.token',
                     '-standby-grants', target / 'grants.json'], {})
    for _ in range(100):
        try:
            probe(edge, reader, backend='xyzsearch')
            break
        except ConnectionRefusedError:
            if gateway.poll() is not None:
                raise ValueError('gateway did not start')
            time.sleep(.02)
    else:
        raise ValueError('gateway unavailable')
    original = quality_gate.run(edge, reader)
    if not quality_gate.validate_report(original):
        raise ValueError('primary gate failed')
    stop(main)
    first_ms = probe(edge, reader, backend='standby')
    probe(edge, 'xyz_unknown', code=502)
    for path in ('/v2/crawl', '/v2/scrape', '/v2/browser', '/agents/reader/mcp'):
        probe(edge, reader, path, code=502)
    result = quality_gate.run(edge, reader, original)
    if not quality_gate.validate_report(result) or result['changes']:
        raise ValueError('standby gate or rank parity failed')
    rss = int(next(line.split()[1] for line in Path(f'/proc/{peer.pid}/status').read_text().splitlines()
                   if line.startswith('VmHWM:')))
    grants = target / 'grants.json'
    valid = json.loads(grants.read_bytes())
    for bad in (dict(valid, generation='f'*64), dict(valid, verified_at=1), dict(valid, readers=[])):
        grants.write_text(json.dumps(bad))
        probe(edge, reader, code=502)
    grants.write_text(json.dumps(valid))
    next(bundle.rglob('sources.json')).write_text('{}')
    try:
        standby.execute(sync)
    except ValueError:
        pass
    else:
        raise ValueError('corrupt bundle accepted')
    probe(edge, reader, backend='standby')
    stop(peer)
    probe(edge, reader, code=502)
    start = time.monotonic()
    serve(primary, config)
    probe(edge, reader, backend='xyzsearch')
    returned = round((time.monotonic()-start)*1000, 3)
    if Legacy.calls:
        raise ValueError('unexpected requests to legacy')
    return dict(documents=documents, sync_ms=sync_ms, first_standby_ms=first_ms, recovery_ms=returned,
                primary_p95_ms=original['p95_ms'], standby_p95_ms=result['p95_ms'], measured=result['measured'],
                rank_changes=len(result['changes']), legacy_requests=Legacy.calls, peak_rss_kib=rss)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--edge', required=True, type=Path)
    parser.add_argument('--candidate', required=True, type=Path)
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as path, ExitStack() as stack:
        print(json.dumps(exercise(parser.parse_args(), Path(path).resolve(), stack), indent=2))
