"""Measure a real v4 release in a new, private scratch store. Linux, Python 3.11+."""

import argparse
import json
import math
import os
import resource
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path
from time import monotonic, sleep

import index_release as releases
import index_standby as standby
import quality_gate as gate
from compare_firecrawl import origin
from eval_extended import digest
from evaluate_search import probe
from index_update import command, reconcile, scope_ids
from scale_corpus import validate_selection
from scale_credits import check_credits, copy_credits, sha


def load(path):
    return json.loads(path.read_bytes())


def dump(path, data):
    with path.open('x', encoding='utf-8') as out:
        json.dump(data, out, sort_keys=True, indent=2, ensure_ascii=False)
        out.write('\n')


def require(ok, message):
    if not ok:
        raise ValueError(message)


def elapsed(start):
    return round(1000 * (monotonic() - start), 3)


def summarize(times):
    require(times and all(math.isfinite(t) and t > 0 for t in times), 'invalid timing')
    values = sorted(times)
    n = len(values)
    return {
        'n': n,
        'p50_ms': round(values[math.ceil(0.50 * n) - 1], 3),
        'p95_ms': values[math.ceil(0.95 * n) - 1],
        'max_ms': round(values[-1], 3),
    }


def thresholds(target, sample, extended):
    require(
        extended['stable'] and not extended['regressions'], 'unstable or regressed extended evaluation'
    )
    if target == 100_000:
        require(sample['p95_ms'] <= 20, '100k single-client p95 exceeded 20 ms')


def check_selection(before, after, removed):
    step = (
        10_000 <= before < 30_000
        and after == 30_000
        or (before, after) in ((30_000, 50_000), (50_000, 100_000))
    )
    require(step, 'invalid release sequence')
    demos = {'https://quotes.toscrape.com/', 'https://books.toscrape.com/'}
    require(
        not removed or (after == 30_000 and set(removed) <= demos),
        'candidate would drop in-scope material',
    )


def check_progress(before, after):
    for data in (before, after):
        require(
            data['errors'] == 0
            and data['robots'] > 0
            and data['batches'] > 0
            and data['pages'] == 18 * data['batches']
            and data['languages'] == {lang: 9 * data['batches'] for lang in ('ja', 'en')},
            'invalid crawl',
        )
    require(
        after['pages'] > before['pages']
        and after['batches'] > before['batches']
        and all(after['languages'][k] > before['languages'][k] for k in ('en', 'ja')),
        'no concurrent bilingual crawl',
    )
    return after['pages'] - before['pages']


def memory_kib(path):
    for line in path.read_text().splitlines():
        if line.startswith('VmHWM:') and line.endswith(' kB'):
            return int(line.split()[1])
    raise ValueError('missing Linux high-water mark')


def environment(work):
    return {
        'PATH': os.environ['PATH'],
        'HOME': str(work),
        'TMPDIR': str(work),
        'RUST_LOG': 'error',
        'XYZ_TOOLS': 'full',
        'XYZ_JOB_DIR': str(work / 'jobs'),
        'XYZ_ALLOW_FETCH': '0',
        'XYZ_ALLOW_INDEX': '0',
        'PYTHONDONTWRITEBYTECODE': '1',
    }


def finish(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(8)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


@contextmanager
def serving(binary, settings, stamp):
    with tempfile.TemporaryDirectory(dir=settings.parent) as tmp, socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = str(sock.getsockname()[1])
        sock.close()
        server = origin('http://127.0.0.1:' + port)
        start = monotonic()
        child = subprocess.Popen(
            [
                binary,
                'serve',
                '--profile',
                'clean',
                '--config',
                settings,
                '--bind',
                '127.0.0.1',
                '--port',
                port,
            ],
            cwd=tmp,
            env=environment(Path(tmp)),
            stdout=subprocess.DEVNULL,
        )
        try:
            releases.wait_ready(server, stamp, child)
            yield server, child, elapsed(start)
        finally:
            finish(child)


def check90(server, token, reference, *, same=False):
    report = gate.run(server, token, reference)
    require(gate.validate_report(report) and not report['failures'], '90-question gate failed')
    require(not same or not report['changes'], 'release rank mismatch')
    return report


def latency(server, token, ranks, parallelism, *, done=None):
    def measure(case):
        keys, body, target = case
        start = monotonic()
        row = probe(server, token, body, target)
        duration = (monotonic() - start) * 1000
        got = [row.get('rank')] if len(keys) == 1 else [row.get('ja'), row.get('en')]
        require(
            row.get('success') is True
            and 'error' not in row
            and 'aborted' not in row
            and got == [ranks[k] for k in keys],
            'nonlocal or changed response under load',
        )
        return duration

    start = monotonic()
    with ThreadPoolExecutor(parallelism) as pool:
        times = list(pool.map(measure, gate.CASES * 3))
        while done and not done():
            require(monotonic() - start < 30, 'crawl stalled during search')
            times.extend(pool.map(measure, gate.CASES))
    return summarize(times)


def during_revisit(binary, pages, work, server, token, ranks):
    control = work / 'crawl'
    control.mkdir()
    progress = control / 'progress.json'
    child = subprocess.Popen(
        [binary, pages, control], cwd=work, env=environment(work), stdout=subprocess.DEVNULL
    )
    try:
        start = monotonic()
        while not progress.is_file():
            require(child.poll() is None and monotonic() - start < 15, 'crawl failed to start')
            sleep(0.02)
        sample = {}
        for n in (1, 5):
            before = load(progress)

            # A short parallel search can finish before one crawl batch does.
            # Repeat entire 90-question sets until a full batch falls inside
            # the interval. Include every request in the latency distribution.
            def completed(start_batch=before['batches']):
                require(child.poll() is None, 'revisit exited before search completed')
                return load(progress)['batches'] >= start_batch + 2

            result = latency(server, token, ranks, n, done=completed)
            after = load(progress)
            # The first completed batch may already have started when the
            # window opened. Only later ones ran entirely within the window.
            result['completed_pages'] = check_progress(before, after)
            result['overlap_lower_bound'] = result['completed_pages'] - 18
            sample[f'c{n}'] = result
        (control / 'stop').touch(exist_ok=False)
        require(child.wait(timeout=12) == 0, 'concurrent crawl failed')
        sample['crawl'] = load(progress)
        check_progress(before, sample['crawl'])
        return sample
    finally:
        finish(child)


def sync(binary, indexer, bundle, target, expected, stamp, report_sha256):
    selection = check_credits(bundle.parent / 'credits', report_sha256)
    start = monotonic()
    standby.execute(['init', '--target', str(target)])
    status = standby.execute(
        [
            'sync',
            '--bundle',
            str(bundle),
            '--target',
            str(target),
            '--indexer',
            indexer,
            '--expect',
            expected,
        ]
    )
    require(status['active'] == stamp and status['readers'] == 1, 'invalid standby')
    ms = elapsed(start)
    generation = target / 'store' / 'generations' / stamp
    actual = command(indexer, generation / 'index', 'inventory')
    require(
        digest(actual) == selection['snapshot'] and len(actual) == selection['selected'],
        'standby content and attributions differ',
    )
    reference = load(generation / 'quality.json')
    token = (target / 'reader.token').read_text()
    with serving(binary, target / 'reader.toml', stamp) as (server, child, ready):
        checked = check90(server, token, reference, same=True)
        rss = memory_kib(Path(f'/proc/{child.pid}/status'))
    return {
        'generation': stamp,
        'report_sha256': report_sha256,
        'sync_ms': ms,
        'startup_ms': ready,
        'rss_kib': rss,
        'measured': checked['measured'],
        'p95_ms': checked['p95_ms'],
    }


def evaluate(server, token, path, pages, previous):
    tool = Path(__file__).with_name('eval_extended.py')
    env = environment(path)
    env['XYZ_MCP_TOKEN'] = token
    check = subprocess.run(
        [
            sys.executable,
            tool,
            '--candidate',
            server.geturl(),
            '--inventory',
            path / 'inventory.json',
            '--pages',
            pages,
            '--split',
            'all',
            '--repeat',
            '2',
            '--previous',
            previous,
        ],
        env=env,
        check=False,
        stdout=subprocess.PIPE,
    )
    result = json.loads(check.stdout)
    dump(path / 'extended618.json', result)
    require(
        check.returncode == 0 and result['complete'] and result['metrics']['all']['questions'] == 618,
        'extended quality check failed: ' + str(result.get('regressions')),
    )
    return result


def evidence_files(path):
    return {name: sha(path / name) for name in ('gate90.json', 'extended618.json', 'inventory.json')}


def complete(work, report_sha256):
    # An update can pass quality but fail under load, during rollback or on
    # the replica. Only make this candidate available after the whole trial.
    pending = work / 'pending'
    dump(pending / 'completed.json', {'files': evidence_files(pending), 'report_sha256': report_sha256})
    pending.rename(work / 'candidate')


def require_completion(previous, report_sha256):
    receipt = previous / 'completed.json'
    require(receipt.is_file() and not receipt.is_symlink(), 'incomplete previous trial')
    proof = load(receipt)
    require(
        proof['files'] == evidence_files(previous) and proof['report_sha256'] == report_sha256,
        'previous trial results changed',
    )


def restore_previous(indexer, previous, path, selection):
    # The benchmark must never acquire a writer lock in a real store.
    baseline = load(previous / 'gate90.json')
    require(gate.validate_report(baseline), 'invalid previous gate')
    snapshot = load(previous / 'extended618.json')
    require(snapshot.get('stable') and not snapshot.get('regressions'), 'invalid previous quality')
    origin_index = previous / 'index'
    require(
        not origin_index.is_symlink() and not any(p.is_symlink() for p in origin_index.rglob('*')),
        'unexpected link in previous index',
    )
    local = path / 'base'
    shutil.copytree(origin_index, local / 'index')
    inventory = command(indexer, local / 'index', 'inventory')
    check_selection(len(inventory), selection['selected'], selection['removed'])
    if len(inventory) >= 30_000:
        require_completion(previous, selection['prior_report'])
        require(load(previous / 'inventory.json') == inventory, 'prior trial has a different index')
    require(
        digest(inventory) == selection['previous'] == snapshot['snapshot'],
        'selection is not based on previous snapshot',
    )
    keys = scope_ids('approved', 'developer', ['ja', 'en'])
    rows = {lang: {u: x['hash'] for u, x in inventory.items() if x['lang'] == lang} for lang in keys}
    scopes, _, _ = reconcile({}, keys, rows, 'baseline', True, inventory, 0, 0)
    dump(local / 'sources.json', {'schema': 1, 'scopes': scopes})
    return local, inventory, baseline


def expand(indexer, local, path, pages, selection, inventory):
    # The release candidate comes exclusively from the approved offline corpus.
    plan = path / 'plan.json'
    proof = {'sha256': selection['pages_sha256'], 'counts': selection['languages']}
    dump(
        plan,
        {
            'source': 'approved',
            'theme': 'developer',
            'languages': ['ja', 'en'],
            'version': proof['sha256'],
            'file': str(pages),
            'complete': proof,
        },
    )
    program = Path(__file__).with_name('index_update.py')
    candidate = path / 'pending'
    process = subprocess.run(
        [
            sys.executable,
            program,
            '--indexer',
            indexer,
            '--base',
            local,
            '--plan',
            plan,
            '--output',
            candidate,
        ],
        check=True,
        env=environment(path),
        stdout=subprocess.PIPE,
    )
    summary = json.loads(process.stdout)
    require(
        summary['documents'] == selection['selected']
        and summary['downloaded_bytes'] == 0
        and summary['changed'] == 0
        and summary['added'] == selection['added']
        and summary['removed'] == len(selection['removed']),
        'unexpected index changes',
    )
    actual = command(indexer, candidate / 'index', 'inventory')
    require(
        digest(actual) == selection['snapshot']
        and inventory.keys() - actual.keys() == set(selection['removed'])
        and all(actual[k] == v for k, v in inventory.items() if k in actual),
        'previous material changed',
    )
    dump(candidate / 'inventory.json', actual)
    return candidate, summary


def cycle(binary, indexer, revisit, previous, selection_dir, work, report_sha256):
    selection = check_credits(selection_dir, report_sha256)
    pages = selection_dir / 'pages.jsonl'
    local, old, reference = restore_previous(indexer, previous, work, selection)
    validate_selection(selection_dir, selection, old)
    copy_credits(selection_dir, work / 'credits', report_sha256)
    target = selection['selected']
    store = work / 'store'
    spec = ['--store', str(store), '--indexer', indexer, '--binary', str(binary)]
    prior = releases.execute(
        ['publish', *spec, '--bootstrap', '--candidate', str(local), '--expected-docs', str(len(old))]
    )['active']
    require(shutil.disk_usage(work).free > 512 * 1024**2, 'insufficient scratch space')
    results = {
        'target': target,
        'before': len(old),
        'prior': prior,
        'binary_sha256': sha(binary),
        'indexer_sha256': sha(Path(indexer)),
        'revisit_sha256': sha(revisit),
        'input_sha256': selection['pages_sha256'],
        'report_sha256': report_sha256,
        'free_before': shutil.disk_usage(work).free,
    }
    token = 'xyz_' + secrets.token_hex(32)
    config = work / 'settings.toml'
    settings = (
        '[search]\nmode="local_only"\nlocal_index_path='
        + json.dumps(str(store))
        + '\nwikipedia_index_path=""\n[mcp]\nauth_token="xyz_'
        + secrets.token_hex(32)
        + '"\n[[mcp.agents]]\nname="reader"\ntools=["search"]\nfetch=false\ntoken="'
        + token
        + '"\n'
    )
    standby.private_write(config, settings.encode())
    with serving(binary, config, prior) as (server, child, startup):
        live = [*spec, '--pid', str(child.pid), '--origin', server.geturl()]
        results['prior_start_ms'] = startup
        first = check90(server, token, reference)
        candidate, results['update'] = expand(indexer, local, work, pages, selection, old)
        check90(server, token, first, same=True)
        print('verified offline update', results['update']['documents'], flush=True, file=sys.stderr)
        # Quality before activation. All work below is private to this run.
        with releases.isolated(str(binary), candidate / 'index') as (preview, key, _):
            fixed = check90(preview, key, reference)
            dump(candidate / 'gate90.json', fixed)
            extended = evaluate(preview, key, candidate, pages, previous / 'extended618.json')
        print('verified fixed and extended questions', flush=True, file=sys.stderr)
        start = monotonic()
        active = releases.execute(
            ['publish', *live, '--candidate', str(candidate), '--expected-docs', str(target)]
        )['active']
        results.update(activate_ms=elapsed(start), active=active)
        try:
            results['gate90'] = check90(server, token, fixed, same=True)
            results['extended'] = extended['metrics']
            results['snapshot'] = extended['snapshot']
            results['c1'] = latency(server, token, fixed['ranks'], 1)
            thresholds(target, results['c1'], extended)
            results['c5'] = latency(server, token, fixed['ranks'], 5)
            results['revisit'] = during_revisit(revisit, pages, work, server, token, fixed['ranks'])
            results['peak_server_kib'] = memory_kib(Path(f'/proc/{child.pid}/status'))
        finally:
            start = monotonic()
            restored = releases.execute(['rollback', *live])
            require(restored['active'] == prior, 'failed to restore previous generation')
            results['rollback_ms'] = elapsed(start)
            check90(server, token, first, same=True)
        start = monotonic()
        require(releases.execute(['rollback', *live])['active'] == active, 'roll forward failed')
        results['reactivate_ms'] = elapsed(start)
        check90(server, token, fixed, same=True)
    with serving(binary, config, active) as (server, _, ready):
        results['restart_ms'] = ready
        check90(server, token, fixed, same=True)
        bundle = work / 'bundle'
        start = monotonic()
        exported = standby.execute(
            [
                'export',
                '--source',
                str(store),
                '--settings',
                str(config),
                '--origin',
                server.geturl(),
                '--bundle',
                str(bundle),
                '--reader',
                'reader',
                '--indexer',
                indexer,
            ]
        )
        require(exported['generation'] == active, 'exported a different generation')
        results.update(export_ms=elapsed(start), export=exported)
    results['standby'] = sync(
        binary, indexer, bundle, work / 'replica', exported['grants_sha256'], active, report_sha256
    )
    results['free_after'] = shutil.disk_usage(work).free
    return results


def scratch(path, inputs):
    work = path.resolve()
    require(
        not path.is_symlink()
        and not work.exists()
        and not any(work.is_relative_to(p.resolve(strict=True)) for p in inputs),
        'use a new private scratch directory outside the inputs',
    )
    work.mkdir(mode=0o700)
    return work


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--work', type=Path, required=True, help='new scratch directory')
    parser.add_argument('--report-sha256', required=True, help='trusted digest from the selection builder')
    actions = parser.add_subparsers(dest='action', required=True)
    run = actions.add_parser('trial')
    run.add_argument('--previous', type=Path, required=True)
    run.add_argument('--selection', type=Path, required=True)
    run.add_argument('--revisit', type=Path, required=True)
    peer = actions.add_parser('standby')
    peer.add_argument('--bundle', type=Path, required=True)
    peer.add_argument('--expect', required=True)
    peer.add_argument('--generation', required=True)
    args = parser.parse_args()
    os.umask(0o077)
    binary = args.binary.resolve(strict=True)
    indexer = str(binary.with_name('rustxng-index'))
    inputs = (
        [args.selection, args.previous]
        if args.action == 'trial'
        else [args.bundle, args.bundle.resolve(strict=True).parent / 'credits']
    )
    work = scratch(args.work, inputs)
    tempfile.tempdir = str(work)
    start = monotonic()
    if args.action == 'trial':
        selection, previous = args.selection.resolve(strict=True), args.previous.resolve(strict=True)
        report = cycle(
            binary,
            indexer,
            args.revisit.resolve(strict=True),
            previous,
            selection,
            work,
            args.report_sha256,
        )
    else:
        report = sync(
            binary,
            indexer,
            args.bundle.resolve(strict=True),
            work / 'replica',
            args.expect,
            args.generation,
            args.report_sha256,
        )
    report.update(
        elapsed_ms=elapsed(start),
        peak_worker_kib=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
        peak_child_kib=resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
    )
    dump(work / 'result.json', report)
    if args.action == 'trial':
        complete(work, args.report_sha256)
    print(json.dumps(report, ensure_ascii=False))


if __name__ == '__main__':
    main()
