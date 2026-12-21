"""Alternate scoped keyword, E5 and BGE queries on the same local v4 snapshot."""
import argparse
from contextlib import ExitStack, contextmanager
import json
import math
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

from compare_firecrawl import origin, request
from eval_extended import (DEFAULT_QUESTIONS, digest, distinct_rank, prior_metrics, questions,
                           required, summarize, validate_corpus)


@contextmanager
def server(binary, index, options, agents=''):
    with TemporaryDirectory() as tmp:
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        token = secrets.token_hex(32)
        base = f'http://127.0.0.1:{port}'
        config = Path(tmp) / 'settings.toml'
        config.write_text(f'''[server]
base_url="{base}"
[search]
mode="local_only"
local_index_path={json.dumps(str(index))}
wikipedia_index_path=""
[mcp]
auth_token="{token}"
{agents}''')
        env = dict(PATH=os.defpath, HOME=tmp, XYZ_MCP_TOKEN=token, XYZ_JOB_DIR=tmp, RUST_LOG='error',
                   XYZ_ALLOW_FETCH='0', XYZ_ALLOW_INDEX='0', XYZ_TOOLS='full', **options)
        command = [binary, 'serve', '--profile', 'clean', '--config', config, '--port', str(port)]
        with subprocess.Popen(command, cwd=tmp, env=env, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL) as proc:
            endpoint = origin(base)
            try:
                for _ in range(100):
                    if proc.poll() is not None:
                        raise RuntimeError('server exited')
                    try:
                        status, reply = request(endpoint, '', '/readyz', None, 2)
                        if status == 200 and reply.get('local_index') and reply.get('engines') == 0:
                            break
                    except OSError:
                        pass
                    time.sleep(.05)
                else:
                    raise RuntimeError('local server did not become ready')
                yield endpoint, token, proc.pid
            finally:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()


def high_water(pid):
    """Linux process high-water marks. Their sum bounds the combined peak."""
    root = Path('/proc')
    if not (root / str(pid)).is_dir():
        return None
    children = {child for file in (root / str(pid) / 'task').glob('*/children')
                for child in file.read_text().split()}
    def rss(process):
        status = (root / str(process) / 'status').read_text().splitlines()
        return next(int(line.split()[1]) for line in status if line.startswith('VmHWM:'))
    rust = rss(pid)
    workers = sum(map(rss, children))
    return dict(server_kib=rust, workers_kib=workers, upper_bound_kib=rust+workers)


def probe(client, variant, case, inventory):
    body = dict(query=case['query'], mode='local', keywords_only=variant == 'keyword', limit=10)
    if case['lang'] != 'mixed':
        body['language'] = {'ja': 'ja-JP', 'en': 'en-US'}[case['lang']]
    sent = time.monotonic()
    status, reply = request(*client[:2], '/api/v1/tools/semantic_search', body, 15)
    elapsed_ms = (time.monotonic() - sent)*1000
    expected = 'keyword' if variant == 'keyword' else variant + '_rrf'
    required(status == 200 and reply['ranking'] == expected and reply['warning'] is None,
             'unexpected fallback or failed retrieval')
    urls = [r['url'] for r in reply['results']]
    required(len(set(urls)) == len(urls) <= 10 and all(url in inventory for url in urls),
             'invalid snapshot')
    needs = case['needs']
    rank, matched = distinct_rank(needs, urls)
    languages = {inventory[url]['lang'] for url in urls}
    return dict(rank=rank, matched=matched, empty=not urls,
                languages=bool(needs) and {n['lang'] for n in needs}.issubset(languages)), elapsed_ms


def metrics(cases, rows):
    scores = summarize(cases, rows)
    for name in ('tune', 'holdout'):
        split = [q for q in cases if q['split'] == name]
        if split:
            scores[name] = summarize(split, rows)
    original = [q for q in cases if q['kind'] == 'url']
    if original:
        ranks = {q['id']: rows[q['id']]['rank'] for q in original}
        scores['legacy'] = dict(
            hits_at_5={lang: sum(0 < ranks[q['id']] <= 5 for q in original if q['lang'] == lang)
                       for lang in ('en', 'ja')},
            python_first=sum(rank == 1 for key, rank in ranks.items() if key.startswith('python.')),
            mixed_both=sum(rank > 0 for key, rank in ranks.items() if key.startswith('mixed.')))
    return scores


def eligibility(baseline, candidate):
    """A candidate must improve held-out natural-language ranking without one-sided losses."""
    from quality_gate import failures
    if 'legacy' not in candidate or 'holdout' not in candidate:
        return ['incomplete_partitions']
    regressions = failures(candidate['legacy'], baseline['legacy'])
    for split in ('tune', 'holdout'):
        for lang, before in baseline[split]['lang'].items():
            after = candidate[split]['lang'][lang]
            for field in ('at_1', 'at_5', 'language_10', 'matched_needs', 'complete_evidence', 'mrr_10'):
                if before[field] is not None and after[field] < before[field]:
                    regressions.append(f'{split}.{lang}.{field}')
    natural = candidate['holdout']['kind'].get('natural', {})
    before = baseline['holdout']['kind'].get('natural', {})
    if not natural.get('answerable') or natural['mrr_10'] <= before['mrr_10']:
        regressions.append('holdout.natural.mrr_10')
    return regressions


def setup(args, cases):
    from local_vectors import load, checksum
    indexer = args.binary.with_name('rustxng-index')
    snapshot = json.loads(subprocess.check_output([indexer, 'inventory', '--index', args.index]))
    validate_corpus(snapshot, args.pages, cases)
    policy = json.loads(args.scope.read_text())
    required(set(policy['urls']) == snapshot.keys(), 'evaluation requires a full-snapshot scope')
    live = {}
    with subprocess.Popen([indexer, 'vector-inputs', '--index', args.index], stdout=subprocess.PIPE) as child:
        for line in child.stdout:
            record = json.loads(line)
            del record['input']
            live[record['url']] = record
    required(child.returncode == 0 and live.keys() == snapshot.keys(), 'incomplete v4 export')
    variants = {'keyword': dict(XYZ_VECTOR_SCOPE=str(args.scope))}
    for key in ('e5', 'bge'):
        directory = getattr(args, key)
        manifest, _ = load(directory)
        required(manifest['model'] == key and manifest['scope'] == checksum(args.scope)
                 and {r['url']: r for r in manifest['documents']} == live, 'stale or partial generation')
        variants[key] = dict(XYZ_VECTOR_SCOPE=str(args.scope), XYZ_VECTOR_PYTHON=sys.executable,
                             XYZ_VECTOR_MODEL=key, XYZ_VECTOR_MODELS=str(args.models),
                             XYZ_VECTOR_GENERATION=str(directory))
    return snapshot, variants


def compare(args):
    cases = questions(args.questions, args.split)
    inventory, variants = setup(args, cases)
    reference = None
    if args.previous:
        prior = json.loads(args.previous.read_text())
        required(prior['benchmark'] == digest(cases) and prior['snapshot'] == digest(inventory),
                 'baseline belongs to another benchmark or snapshot')
        prior_metrics(cases, prior, digest(cases))
        reference = digest(prior['rows'])
    methods = list(variants)
    rows = {k: {} for k in methods}
    times = {k: [] for k in methods}
    with ExitStack() as stack:
        clients = {k: stack.enter_context(server(args.binary, args.index, options))
                   for k, options in variants.items()}
        # Always use a fixed non-benchmark warmup. Measure startup explicitly.
        warm = dict(query='documentation', lang='en', needs=[])
        cold = {k: probe(clients[k], k, warm, inventory)[1] for k in methods}
        start = time.monotonic()
        for n, q in enumerate(cases):
            offset = n % len(methods)
            for k in methods[offset:] + methods[:offset]:
                row, elapsed = probe(clients[k], k, q, inventory)
                rows[k][q['id']] = row
                times[k].append(elapsed)
        elapsed_ms = (time.monotonic() - start) * 1000
        memory = {k: high_water(clients[k][2]) for k in methods}
    scores = {k: metrics(cases, rows[k]) for k in methods}
    variants = {}
    for method, durations in times.items():
        ordered = sorted(durations)
        results = dict(metrics=scores[method], measured=len(cases), outcome=digest(rows[method]),
                       warmup_ms=round(cold[method], 3), elapsed_ms=round(sum(ordered), 3),
                       p95_ms=round(ordered[math.ceil(.95*len(ordered))-1], 3),
                       memory=memory[method])
        if method != 'keyword':
            results['blockers'] = eligibility(scores['keyword'], scores[method])
            if reference and reference != digest(rows['keyword']):
                results['blockers'].append('keyword_baseline_changed')
        variants[method] = results
    return dict(schema=1, method='scoped-local-rrf60-first-v1', documents=len(inventory),
                reference=reference, benchmark=digest(cases), snapshot=digest(inventory), split=args.split,
                elapsed_ms=round(elapsed_ms, 3), variants=variants)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('binary', 'index', 'models', 'e5', 'bge', 'scope'):
        parser.add_argument('--'+name, type=Path, required=True)
    parser.add_argument('--pages', type=Path, action='append', required=True)
    parser.add_argument('--questions', type=Path, default=DEFAULT_QUESTIONS)
    parser.add_argument('--split', choices=['tune', 'all'], default='tune')
    parser.add_argument('--previous', type=Path, help='matching eval_extended.py result for keyword comparison')
    args = parser.parse_args()
    for name in ('binary', 'index', 'models', 'e5', 'bge', 'scope'):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    print(json.dumps(compare(args), indent=2))


if __name__ == '__main__':
    main()
