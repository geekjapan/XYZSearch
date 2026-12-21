"""Gate a local index release on 90 fixed requests. stdout is a reusable report."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import time

from evaluate_search import TARGETS, PYTHON_TARGETS, MIXED_TARGETS, origin, probe


def questions():
    for suite, cases in [('default', TARGETS), ('python', PYTHON_TARGETS), ('mixed', MIXED_TARGETS)]:
        for lang, targets in cases.items():
            count = 0
            for target, queries in targets.items():
                for query in queries:
                    count += 1
                    body = dict(query=query, mode='local', limit=10 if lang == 'mixed' else 5)
                    if lang != 'mixed':
                        body.update(lang=lang, country={'ja': 'JP', 'en': 'US'}[lang])
                    keys = [f'{suite}.{edition}.{count:02}' for edition in
                            (('ja', 'en') if lang == 'mixed' else (lang,))]
                    yield keys, body, target


CASES = list(questions())
BENCHMARK = hashlib.sha256(json.dumps(CASES, sort_keys=True).encode()).hexdigest()


def summarize(ranks):
    hits = {lang: sum(bool(ranks[keys[0]]) for keys, body, _ in CASES if body.get('lang') == lang)
            for lang in ('ja', 'en')}
    return dict(hits_at_5=hits,
                python_first=sum(rank == 1 for key, rank in ranks.items() if key.startswith('python.')),
                mixed_both=sum(all(ranks[key] for key in keys) for keys, _, _ in CASES if len(keys) == 2))


def failures(scores, previous):
    errors = []
    for lang, hits in scores['hits_at_5'].items():
        if hits < 38:
            errors.append(lang + ':below_floor')
        if previous and hits < previous['hits_at_5'][lang]:
            errors.append(lang + ':regression')
    if scores['python_first'] != 40:
        errors.append('python:expected_first')
    if scores['mixed_both'] != 10:
        errors.append('mixed:missing_edition')
    return errors


def validate_report(report):
    """Recompute scores before trusting a prior generation or accepting a candidate."""
    if not isinstance(report, dict) or report.get('benchmark') != BENCHMARK:
        return False
    if (report.get('passed') is not True or report.get('failures') != []
            or report.get('errors') != {} or report.get('measured') != 90):
        return False
    ranks = report.get('ranks')
    if not isinstance(ranks, dict) or len(ranks) != 100:
        return False
    for keys, body, _ in CASES:
        for key in keys:
            rank = ranks.get(key)
            if type(rank) is not int or not 0 <= rank <= body['limit']:
                return False
    scores = summarize(ranks)
    return not failures(scores, None) and all(report.get(k) == v for k, v in scores.items())


def run(server, token, previous=None):
    start = time.monotonic()
    ranks = {key: None for keys, _, _ in CASES for key in keys}
    times, errors = [], {}
    for keys, body, target in CASES:
        sent = time.monotonic()
        row = probe(server, token, body, target)
        elapsed = (time.monotonic() - sent) * 1000
        result = [row.get('rank')] if len(keys) == 1 else [row.get('ja'), row.get('en')]
        if (row.get('success') is not True or 'error' in row or 'aborted' in row or
                any(type(v) is not int or not 0 <= v <= body['limit'] for v in result)):
            errors[keys[0]] = row.get('aborted') or row.get('error') or 'invalid rank'
            if 'aborted' in row:
                break
            continue
        times.append(elapsed)
        ranks.update(zip(keys, result))
    scores = summarize(ranks)
    failed = failures(scores, previous)
    if errors or len(times) != 90 or None in ranks.values():
        failed.append('incomplete')
    changes = [] if not previous else [
        dict(case=k, before=previous['ranks'][k], after=v)
        for k, v in ranks.items() if previous['ranks'][k] != v]
    return dict(benchmark=BENCHMARK, passed=not failed, failures=failed, ranks=ranks, errors=errors,
                changes=changes, measured=len(times), **scores,
                p95_ms=round(sorted(times)[math.ceil(.95 * len(times)) - 1], 3) if times else None,
                elapsed_ms=round((time.monotonic() - start) * 1000, 3))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--candidate', type=origin, required=True)
    reference = parser.add_mutually_exclusive_group(required=True)
    reference.add_argument('--bootstrap', action='store_true', help='initial release only')
    reference.add_argument('--previous', type=Path, help='last approved JSON report')
    args = parser.parse_args(argv)
    token = os.getenv('XYZ_MCP_TOKEN')
    if not token:
        parser.error('set XYZ_MCP_TOKEN')
    previous = None
    if args.previous:
        try:
            previous = json.loads(args.previous.read_text(encoding='utf-8'))
        except (OSError, ValueError, RecursionError):
            pass
        if not validate_report(previous):
            print(json.dumps(dict(passed=False, failures=['invalid_previous'])))
            return 1
    result = run(args.candidate, token, previous)
    print(json.dumps(result, indent=2))
    return 0 if validate_report(result) else 1


if __name__ == '__main__':
    raise SystemExit(main())
