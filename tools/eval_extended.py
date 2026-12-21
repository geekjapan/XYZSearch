"""Evaluate local URL discovery and evidence against a frozen v4 snapshot."""
import argparse
from collections import defaultdict
import hashlib
from http.client import HTTPException
from ipaddress import ip_address
import json
import math
import os
from pathlib import Path
import time
import unicodedata
from urllib.parse import unquote, urlsplit

from compare_firecrawl import origin, request
from evaluate_search import matches, valid_url
from index_update import fingerprint
from quality_gate import CASES


KINDS = {'natural', 'identifier', 'ambiguous', 'version', 'mixed', 'multi', 'noanswer'}
LANGS = {'ja', 'en', 'mixed'}
SPLITS = {'tune', 'holdout'}
DEFAULT_QUESTIONS = Path(__file__).parent / 'eval/extended.jsonl'


def normalized(text):
    return ' '.join(unicodedata.normalize('NFKC', text).casefold().split())


def digest(data):
    return hashlib.sha256(json.dumps(data, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


class Invalid(ValueError):
    """Only these diagnostic strings are safe to print."""


def required(ok, message):
    if not ok:
        raise Invalid(message)


def label(value, limit=128):
    return (isinstance(value, str) and value.strip() and len(value) <= limit
            and all(c.isprintable() or c == '\u3000' for c in value))


def public_url(value, *, source=False):
    if not valid_url(value) or not value.startswith('https://'):
        return False
    parts = urlsplit(value)
    host = parts.hostname.rstrip('.')
    if not source and parts.fragment:
        return False
    try:
        return ip_address(host).is_global
    except ValueError:
        return ('.' in host and not host.endswith(('.localhost', '.internal', '.local'))
                and not host.replace('.', '').isdigit() and '%' not in host)


def original():
    """Keep the 90 requests' wording and target semantics, grouping both editions."""
    for keys, body, target in CASES:
        lang = body.get('lang', 'mixed')
        targets = [target] if isinstance(target, str) else target
        needs = [dict(lang=key.split('.')[1], target=url) for key, url in zip(keys, targets)]
        name = keys[0] if len(keys) == 1 else 'mixed.' + keys[0].split('.')[-1]
        host = targets[0].split('/', 1)[0]
        theme = 'python' if 'python.org' in host else 'rust' if 'rust-lang.org' in host else (
            'mdn' if 'mozilla.org' in host else 'wikipedia')
        yield dict(id=name, theme=theme, lang=lang, query=body['query'], kind='url',
                   split='tune', needs=needs)


def distinct_rank(needs, urls):
    """Earliest prefix supplying each requirement from a different result URL."""
    slots = {}
    edges = [[i for i, need in enumerate(needs)
              if (matches(url, need['target']) if 'target' in need else url in need['urls'])]
             for url in urls]

    def assign(position, seen):
        for need in edges[position]:
            if need in seen:
                continue
            seen.add(need)
            if need not in slots or assign(slots[need], seen):
                slots[need] = position
                return True
        return False

    for position in range(len(urls)):
        assign(position, set())
        if slots and len(slots) == len(needs):
            return position + 1, len(slots)
    return 0, len(slots)


def questions(path, split):
    cases = list(original())
    ids = {q['id'] for q in cases}
    queries = {(q['lang'], normalized(q['query'])) for q in cases}
    ownership = {('query', query): 'tune' for _, query in queries}
    for number, line in enumerate(path.read_text().splitlines(), 1):
        row = json.loads(line)
        error = f'question {number}'
        fields = {'id', 'lang', 'theme', 'kind', 'split', 'family', 'query', 'needs'}
        required(isinstance(row, dict) and fields <= row.keys() <= fields | {'source'}
                 and row['lang'] in LANGS and row['split'] in SPLITS and row['kind'] in KINDS
                 and all(label(row[k]) for k in ('id', 'theme', 'family')) and label(row['query'], 512),
                 error + ': invalid fields')
        source = row.get('source')
        required((source is None and row['kind'] == 'noanswer') or public_url(source, source=True),
                 error + ': expected a public source')
        query = (row['lang'], normalized(row['query']))
        required(row['id'] not in ids and query not in queries, error + ': repeated id or query')
        ids.add(row['id'])
        queries.add(query)
        needs = row['needs']
        required(isinstance(needs, list) and len(needs) <= 10
                 and (not needs) == (row['kind'] == 'noanswer')
                 and (row['kind'] != 'multi' or len(needs) >= 2), error + ': invalid needs')
        answers = set()
        for need in needs:
            required(isinstance(need, dict) and need.keys() == {'lang', 'urls', 'evidence'}
                     and need['lang'] in {'en', 'ja'}
                     and isinstance(need['urls'], list) and need['urls']
                     and all(public_url(url) for url in need['urls'])
                     and len(set(need['urls'])) == len(need['urls'])
                     and isinstance(need['evidence'], list) and need['evidence']
                     and all(isinstance(phrase, str) and phrase.strip() for phrase in need['evidence']),
                     error + ': invalid answer')
            answers.update(need['urls'])
        required(not needs or distinct_rank(needs, sorted(answers))[0],
                 error + ': requirements need different documents')
        keys = [('family', normalized(row['family'])), ('query', query[1])]
        for url in answers:
            parts = urlsplit(url)
            keys.append(('url', parts.hostname, unquote(parts.path).rstrip('/')))
        for key in keys:
            required(ownership.setdefault(key, row['split']) == row['split'],
                     error + ': family, query or answer URL crosses partitions')
        cases.append(row)
    if split == 'all':
        extra = cases[len(CASES):]
        required(len(cases) >= 500 and {q['split'] for q in extra} == SPLITS
                 and {q['kind'] for q in extra} == KINDS and {q['lang'] for q in extra} == LANGS,
                 'full evaluation needs 500 questions, both splits, all kinds and languages')
    selected = [q for q in cases if split in ('all', q['split'])]
    required(selected, 'empty evaluation partition')
    return selected


def validate_corpus(inventory, paths, cases):
    """Validate frozen answers and evidence before doing any searches."""
    required(isinstance(inventory, dict) and inventory, 'invalid inventory')
    for url, record in inventory.items():
        required(valid_url(url) and isinstance(record, dict) and isinstance(record.get('lang'), str)
                 and type(record.get('hash')) is int, 'invalid v4 inventory')
    expected = defaultdict(list)
    for row in cases:
        for need in row['needs']:
            for url in need.get('urls', []):
                expected[url].append((row['id'], need))
    seen = set()
    for path in paths:
        with path.open(encoding='utf-8') as file:
            for line in file:
                page = json.loads(line)
                url = page['url']
                current = inventory.get(url)
                required(current and current['lang'] == page['lang'] and current['hash'] == fingerprint(page),
                         'an input document does not match the v4 snapshot')
                if url not in expected:
                    continue
                title, body = normalized(page['title']), normalized(page['body'])
                for key, need in expected[url]:
                    required(need['lang'] == page['lang'] and any(
                        normalized(phrase) in title or normalized(phrase) in body for phrase in need['evidence']),
                        f'{key}: evidence or language mismatch')
                seen.add(url)
    required(seen == expected.keys(), 'an accepted document is missing from the supplied JSONL')


def probe(case, server, token, inventory):
    body = dict(query=case['query'], mode='local', limit=10)
    if case['lang'] != 'mixed':
        body.update(lang=case['lang'], country={'ja': 'JP', 'en': 'US'}[case['lang']])
    try:
        status, reply = request(server, token, '/v2/search', body, 45)
        if reply.get('fallbackUsed') is True:
            return dict(error='external')
        if status != 200 or reply.get('success') is not True or reply.get('fallbackUsed') is not False:
            return dict(error='unconfirmed_local')
        hits = reply['data']['web']
        if not isinstance(hits, list) or len(hits) > 10:
            return dict(error='invalid_results')
        urls = [hit['url'] for hit in hits]
        if len(set(urls)) != len(urls) or not all(url in inventory for url in urls):
            return dict(error='invalid_snapshot')
        needs = case['needs']
        languages = {inventory[url]['lang'] for url in urls}
        rank, matched = distinct_rank(needs, urls)
        return dict(rank=rank, matched=matched, empty=not urls,
                    languages=bool(needs) and {n['lang'] for n in needs}.issubset(languages))
    except (ValueError, KeyError, TypeError, AttributeError, HTTPException, OSError, RecursionError) as error:
        return dict(error=type(error).__name__)


def ratio(number, total):
    return round(number / total, 6) if total else None


def summary(rows):
    answerable = sum(bool(q['needs']) for q, _ in rows)
    count = len(rows)
    errors = sum('error' in row for _, row in rows)
    attempted = sum(row.get('error') != 'not_run' for _, row in rows)
    empty = sum(not q['needs'] and row.get('empty', False) for q, row in rows)
    ranks = [row.get('rank', 0) for q, row in rows if q['needs']]
    evidence = [(q, r) for q, r in rows if q['kind'] not in ('url', 'noanswer')]
    needs = sum(len(q['needs']) for q, _ in evidence)
    matched = sum(row.get('matched', 0) for _, row in evidence)
    coverage = sum(row.get('languages', False) for _, row in rows)
    external = sum(row.get('error') == 'external' for _, row in rows)
    misses = ranks.count(0)
    complete_evidence = sum(bool(row.get('rank')) for _, row in evidence)
    totals = dict(questions=count, attempted=attempted, errors=errors, answerable=answerable,
                  empty_correct=empty, empty_accuracy=ratio(empty, count - answerable),
                  mrr_10=ratio(sum(1/rank for rank in ranks if rank), answerable),
                  misses=misses, miss_rate=ratio(misses, answerable),
                  language_10=coverage, language_10_rate=ratio(coverage, answerable),
                  needs=needs, matched_needs=matched, evidence_rate=ratio(matched, needs),
                  evidence_questions=len(evidence), complete_evidence=complete_evidence,
                  complete_evidence_rate=ratio(complete_evidence, len(evidence)),
                  external=external, external_rate=ratio(external, attempted))
    for limit in (1, 5):
        good = sum(0 < rank <= limit for rank in ranks) + empty
        totals[f'at_{limit}'] = good
        totals[f'at_{limit}_rate'] = ratio(good, count)
    return totals


def summarize(cases, rows):
    pairs = [(q, rows[q['id']]) for q in cases]
    metrics = {'all': summary(pairs)}
    for name in ('lang', 'theme', 'kind', 'split'):
        groups = defaultdict(list)
        for q, row in pairs:
            groups[q[name]].append((q, row))
        metrics[name] = {key: summary(group) for key, group in groups.items()}
    return metrics


def prior_metrics(cases, report, benchmark):
    required(report['schema'] == 1 and report['benchmark'] == benchmark
             and report['stable'] is True and report['complete'] is True
             and report['changed'] == [], 'unrelated or incomplete previous evaluation')
    rows = report['rows']
    required(isinstance(rows, dict) and len(rows) == len(cases), 'unexpected prior row count')
    for q in cases:
        row = rows[q['id']]
        rank, matched = row['rank'], row['matched']
        needs = len(q['needs'])
        required(row.keys() == {'rank', 'matched', 'empty', 'languages'}
                 and type(rank) is int and 0 <= rank <= 10 and type(matched) is int
                 and 0 <= matched <= needs and bool(rank) == (matched == needs > 0)
                 and (not rank or rank >= needs) and type(row['empty']) is bool
                 and type(row['languages']) is bool and (needs or not row['languages'])
                 and (not row['empty'] or not (matched or row['languages'])), 'invalid prior rank')
    metrics = summarize(cases, rows)
    required(metrics == report['metrics'], 'invalid previous metrics')
    return metrics


def measure(cases, server, token, inventory):
    started = time.monotonic()
    rows, times = {}, []
    stopped = False
    for q in cases:
        if stopped:
            rows[q['id']] = dict(error='not_run')
            continue
        sent = time.monotonic()
        row = probe(q, server, token, inventory)
        times.append(1000 * (time.monotonic() - sent))
        rows[q['id']] = row
        stopped = row.get('error') == 'external'
    return rows, dict(attempted=len(times), outcome=digest(rows),
                      errors=sum('error' in r for r in rows.values()),
                      external=sum(r.get('error') == 'external' for r in rows.values()), elapsed_ms=round(1000 * (time.monotonic() - started), 3),
                      p95_ms=round(sorted(times)[math.ceil(.95 * len(times)) - 1], 3))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--candidate', type=origin, required=True)
    parser.add_argument('--inventory', type=Path, required=True)
    parser.add_argument('--pages', type=Path, action='append', required=True)
    parser.add_argument('--questions', type=Path, default=DEFAULT_QUESTIONS)
    parser.add_argument('--split', choices=['tune', 'holdout', 'all'], default='tune')
    parser.add_argument('--repeat', type=int, choices=range(1, 11), default=1)
    parser.add_argument('--previous', type=Path)
    args = parser.parse_args(argv)
    token = os.getenv('XYZ_MCP_TOKEN')
    if not token:
        parser.error('set XYZ_MCP_TOKEN')
    try:
        cases = questions(args.questions, args.split)
        inventory = json.loads(args.inventory.read_text())
        validate_corpus(inventory, args.pages, cases)
        benchmark = digest(cases)
        previous = None
        if args.previous:
            previous = prior_metrics(cases, json.loads(args.previous.read_text()), benchmark)
    except (ValueError, KeyError, OSError, TypeError, AttributeError, RecursionError) as error:
        print(json.dumps({'invalid': str(error) if isinstance(error, Invalid) else type(error).__name__}))
        return 1
    start = time.monotonic()
    rows, first = measure(cases, args.candidate, token, inventory)
    timings, changed = [first], set()
    metrics = summarize(cases, rows)
    complete = not metrics['all']['errors']
    for _ in range(1, args.repeat):
        if not complete:
            break
        again, elapsed = measure(cases, args.candidate, token, inventory)
        timings.append(elapsed)
        changed.update(key for key in rows if rows[key] != again[key])
        complete = all('error' not in value for value in again.values())
    regressions = [] if previous is None else [
        f'{lang}:{key}' for lang, stats in metrics['lang'].items() for key in (
            'at_1', 'at_5', 'language_10', 'matched_needs', 'complete_evidence', 'mrr_10')
        if stats[key] is not None and stats[key] < previous['lang'][lang][key]]
    result = dict(schema=1, benchmark=benchmark, snapshot=digest(inventory), split=args.split,
                  complete=complete, stable=complete and not changed, changed=sorted(changed),
                  regressions=regressions, metrics=metrics, rows=rows, timings=timings,
                  elapsed_ms=round(1000 * (time.monotonic() - start), 3))
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return int(not result['stable'] or bool(regressions))


if __name__ == '__main__':
    raise SystemExit(main())
