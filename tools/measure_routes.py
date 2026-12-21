"""Measure one release route_matrix invocation on Linux, offline and in a clean process."""
import argparse
from collections import defaultdict
import hashlib
import json
from math import ceil
import os
from pathlib import Path
import resource
import subprocess
import tempfile

COMMON = {'mcp', 'rest', 'v2'}
ALL = COMMON | {f'{kind}_{name}' for kind in ('mcp', 'rest')
                for name in ('evidence', 'verify', 'compare')}


def summarize(output, expected, runs=30):
    groups = defaultdict(dict)
    for line in output.splitlines():
        if not line.startswith('matrix '):
            continue
        _, route, run, micros, reads, robots = line.split()
        run, micros, reads, robots = map(int, [run, micros, reads, robots])
        if (not 1 <= run <= runs or run in groups[route] or micros <= 0
                or reads != 2 or robots < 0):
            raise ValueError('invalid paired measurement')
        groups[route][run] = (micros, reads, robots)
    if set(groups) != expected or any(len(s) != runs for s in groups.values()):
        raise ValueError('missing or unexpected measurement')
    result = {}
    for route, samples in groups.items():
        times, reads, robots = zip(*samples.values())
        ordered = sorted(times)
        result[route] = dict(samples=runs, p50_us=ordered[ceil(.5 * runs)-1],
                             p95_us=ordered[ceil(.95 * runs)-1],
                             document_gets=sum(reads), policy_gets=sum(robots))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('folder', type=Path, help='release binaries and route_matrix named matrix')
    parser.add_argument('mode', choices=['all', 'common'])
    args = parser.parse_args()
    folder = args.folder.resolve(strict=True)
    artifacts = {}
    for name in ('xyzsearch', 'rustxng-index', 'matrix'):
        path = folder / name
        with path.open('rb') as stream:
            digest = hashlib.file_digest(stream, 'sha256').hexdigest()
        artifacts[name] = dict(size=path.stat().st_size, sha256=digest)
    with tempfile.TemporaryDirectory() as work:
        result = subprocess.run([folder / 'matrix', '--ignored', '--exact',
                                 f'compare_{args.mode}_routes', '--nocapture'],
                                cwd=work, env={'PATH': os.environ['PATH'], 'HOME': work},
                                check=True, text=True, stdout=subprocess.PIPE, timeout=180)
    peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    routes = summarize(result.stdout, ALL if args.mode == 'all' else COMMON)
    print(json.dumps(dict(artifacts=artifacts, mode=args.mode, peak_rss_kib=peak, routes=routes),
                     sort_keys=True))


if __name__ == '__main__':
    main()
