"""Build a private, verified next v4 generation. Never edit or publish the input."""
import argparse
from collections import Counter
import fcntl
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import time
from zipfile import BadZipFile

import python_docs


def command(binary, index, *args):
    result = subprocess.run([binary, *args, '--index', index], capture_output=True, check=False)
    if result.returncode:
        raise ValueError(f'{args[0]} failed (exit {result.returncode})')
    return json.loads(result.stdout)


def fingerprint(row):
    # Match src/localindex/schema.rs, including UTF-8 byte count and endianness.
    title = row['title'].encode()
    h = hashlib.sha256(len(title).to_bytes(8, 'little') + title + row['body'].encode())
    return int.from_bytes(h.digest()[:8], 'little')


def name(value):
    if not isinstance(value, str) or not re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}', value):
        raise ValueError('invalid source, theme, version or language')
    return value


def scope_ids(source, theme, languages):
    if not isinstance(languages, list) or not languages or len(languages) != len(set(languages)):
        raise ValueError('expected unique languages')
    return {name(lang): f'{name(source)}/{name(theme)}/{lang}' for lang in languages}


def python_input(args, work, keys, scopes, current):
    network = 0
    if args.archives:
        paths = {lang: args.archives / f'{lang}.zip' for lang in ('en', 'ja')}
    else:
        from python_archives import fetch_pair
        paths, network = fetch_pair(args.cache, args.python)
    archives, checksums = {}, {}
    reusable = bool(args.expected_pairs)
    versions = set()
    for lang, path in paths.items():
        if path.stat().st_size > 80 * 1024 * 1024:
            raise ValueError('oversized archive')
        data = path.read_bytes()
        archives[lang] = BytesIO(data)
        checksums[lang] = hashlib.sha256(data).hexdigest()
        prev = scopes.get(keys[lang], {})
        urls = prev.get('urls', {})
        versions.add(prev.get('version'))
        if (not prev.get('complete') or prev.get('archive_sha256') != checksums[lang]
                or len(urls) != args.expected_pairs
                or any(current.get(u) != dict(lang=lang, hash=h) for u, h in urls.items())):
            reusable = False
    if reusable and len(versions) == 1:
        version = versions.pop()
        if version.startswith(args.python + '.'):
            return None, version, network, checksums
    records = work / 'python.jsonl'
    with records.open('w', encoding='utf-8') as out:
        en, version = python_docs.write_archive(archives['en'], 'en', out)
        ja, _ = python_docs.write_archive(archives['ja'], 'ja', out, version)
    if not version.startswith(args.python + '.') or en != ja:
        raise ValueError('inconsistent Python distribution')
    # A smaller, otherwise valid ZIP must not silently authorize deletions.
    if args.expected_pairs is not None and en != args.expected_pairs:
        raise ValueError('unexpected Python distribution size')
    return records, version, network, checksums


def compare(records, incoming, inventory, delta, proof=None):
    digest = hashlib.sha256()
    changed = set()
    with records.open('rb') as src, delta.open('wb') as out:
        for n in range(100_001):
            line = src.readline(2 * 1024 * 1024 + 2)
            if not line:
                break
            if n == 100_000 or len(line.rstrip(b'\r\n')) > 2 * 1024 * 1024:
                raise ValueError('JSONL exceeds the import limit')
            digest.update(line)
            row = json.loads(line)
            if (not isinstance(row, dict) or set(row) != {'url', 'lang', 'title', 'body'}
                    or not all(isinstance(v, str) for v in row.values())
                    or row['lang'] not in incoming or len(row['url'].encode()) > 8192):
                raise ValueError(f'invalid row {n+1}')
            url, lang = row['url'], row['lang']
            if any(url in rows for rows in incoming.values()):
                raise ValueError('duplicate URL')
            value = fingerprint(row)
            incoming[lang][url] = value
            if inventory.get(url) != {'lang': lang, 'hash': value}:
                out.write(line.rstrip(b'\r\n') + b'\n')
                changed.add(url)
    counts = {lang: len(entries) for lang, entries in incoming.items()}
    if not all(counts.values()):
        raise ValueError('missing language')
    if proof is not None and proof != dict(sha256=digest.hexdigest(), counts=counts):
        raise ValueError('incomplete or changed distribution')
    return changed


def reconcile(scopes, keys, incoming, version, complete, current, now, minimum):
    """Only release URLs formerly owned by this scope and still matching its copy."""
    dropped, state = {}, dict(scopes)
    for lang, key in keys.items():
        prev = scopes.get(key, {})
        old = prev.get('urls', {})
        urls = incoming[lang] if complete else {**old, **incoming[lang]}
        for url in old.keys() - urls.keys():
            dropped[url] = dict(hash=old[url], lang=lang)
        interval = minimum
        if old == urls:
            interval = min(max(prev.get('interval', minimum) * 2, minimum), max(minimum, 604800))
        state[key] = dict(version=version, complete=complete, urls=urls,
                          checked=now, interval=interval, next_check=now + interval)
    retained = {url for entry in state.values() for url in entry['urls']}
    remove = {url for url, data in dropped.items() if url not in retained and current.get(url) == data}
    return state, remove, len(retained & dropped.keys())


def update(args, work):
    if args.output.exists() or args.output.is_symlink():
        raise ValueError('output must be new')
    base = args.base.resolve(strict=True)
    source = base
    scopes = {}
    if (base / 'index').is_dir():
        source = base / 'index'
        previous = json.loads((base / 'sources.json').read_text(encoding='utf-8'))
        if previous['schema'] != 1 or not isinstance(previous['scopes'], dict):
            raise ValueError('invalid source history')
        scopes = previous['scopes']
    if args.plan:
        plan = json.loads(args.plan.read_text(encoding='utf-8'))
        keys = scope_ids(plan['source'], plan['theme'], plan['languages'])
    else:
        keys = scope_ids('python', args.theme, ['en', 'ja'])
    now = int(time.time())
    if args.due and all(scopes.get(k, {}).get('next_check', 0) > now for k in keys.values()):
        return dict(skipped=True, downloaded_bytes=0, reason='not_due')
    proof = None
    if args.plan:
        records = args.plan.parent / plan['file']
        version, network = name(plan['version']), 0
        proof = plan.get('complete')
        complete = proof is not None
    staged = work / 'generation'
    staged.mkdir()
    index = staged / 'index'

    def run(*params):
        return command(args.indexer, index, *params)

    snapshot = command(args.indexer, source, 'backup', index)
    (index / 'backup-manifest.json').unlink()
    current = run('inventory')
    if snapshot['schema_version'] != 4 or len(current) != snapshot['num_docs']:
        raise ValueError('invalid v4 snapshot')
    if args.python:
        records, version, network, checksums = python_input(args, work, keys, scopes, current)
        complete = args.expected_pairs is not None
    delta = work / 'delta.jsonl'
    if records is None:
        incoming = {lang: scopes[key]['urls'] for lang, key in keys.items()}
        writes = set()
    else:
        incoming = {lang: {} for lang in keys}
        writes = compare(records, incoming, current, delta, proof)
    if args.python:
        en, ja = [{url.removeprefix(python_docs.BASE[lang]) for url in incoming[lang]}
                  for lang in ('en', 'ja')]
        if ja != en:
            raise ValueError('unpaired Python manuals')
    state, remove, shared = reconcile(scopes, keys, incoming, version, complete,
                                      current, now, args.min_interval)
    if args.python:
        for lang, key in keys.items():
            state[key]['archive_sha256'] = checksums[lang]
    additions = writes - current.keys()
    before = Counter((current[u]['lang'], current[u]['hash']) for u in remove)
    after = Counter((lang, h) for lang, rows in incoming.items() for u, h in rows.items() if u in additions)
    moved = sum((before & after).values())
    if writes:
        run('import-jsonl', delta)
    for url in sorted(remove):
        if not run('delete-url', url)['deleted']:
            raise ValueError('URL disappeared from staging')
    if writes or remove:
        run('compact')
        expected = {u: v for u, v in current.items() if u not in remove}
        for lang, rows in incoming.items():
            expected.update({u: dict(lang=lang, hash=h) for u, h in rows.items()})
        if run('inventory') != expected:
            raise ValueError('staged URL, language or content differs from plan')
    report = run('verify')
    if (not report['ok'] or not report['checksum_ok'] or report['schema_version'] != 4
            or report['num_docs'] != len(current) + len(additions) - len(remove)):
        raise ValueError('staged verification failed')
    with (staged / 'sources.json').open('x', encoding='utf-8') as dest:
        json.dump(dict(schema=1, scopes=state), dest, sort_keys=True, ensure_ascii=False)
        dest.flush()
        os.fsync(dest.fileno())
    staged.rename(args.output)
    return dict(reused_manifest=records is None, added=len(additions), changed=len(writes)-len(additions), removed=len(remove),
                moved=moved, retained_shared=shared, downloaded_bytes=network, version=version,
                documents=report['num_docs'], index_bytes=report['total_bytes'], complete=complete)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--base', required=True, type=Path, help='existing generation or original v4 index')
    parser.add_argument('--output', required=True, type=Path, help='new generation directory')
    parser.add_argument('--indexer', default='rustxng-index')
    parser.add_argument('--due', action='store_true')
    parser.add_argument('--min-interval', type=int, default=86400)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--plan', type=Path, help='trusted offline manifest')
    mode.add_argument('--python', help='official manual series, e.g. 3.15')
    location = parser.add_mutually_exclusive_group()
    location.add_argument('--archives', type=Path, help='local directory containing en.zip and ja.zip')
    location.add_argument('--cache', type=Path, help='explicitly fetch from docs.python.org using this cache')
    parser.add_argument('--expected-pairs', type=int, help='confirm complete Python distribution size')
    parser.add_argument('--theme', default='docs')
    args = parser.parse_args()
    if (args.min_interval < 1 or (args.python is not None and not re.fullmatch(r'3\.\d{1,2}', args.python))
            or bool(args.python) != bool(args.archives or args.cache)
            or (args.plan and args.expected_pairs is not None)):
        parser.error('use --plan or --python with --archives or --cache and a positive interval')
    start = time.monotonic()
    os.umask(0o077)
    try:
        parent = args.output.parent.resolve(strict=True)
        if parent.is_relative_to(args.base.resolve(strict=True)):
            raise ValueError('keep staging separate from the source')
        with (parent / '.index-update.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with TemporaryDirectory(dir=parent, prefix='.stage-') as tmp:
                report = update(args, Path(tmp))
    except (OSError, ValueError, KeyError, TypeError, BadZipFile, RecursionError) as error:
        parser.error(str(error))
    print(json.dumps(dict(report, elapsed_ms=round((time.monotonic()-start)*1000, 3))))


if __name__ == '__main__':
    main()
