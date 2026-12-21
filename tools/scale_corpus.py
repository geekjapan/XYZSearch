"""Prepare a reproducible, exact-size release candidate from approved offline inputs."""

import argparse
import hashlib
import json
import re
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit

from eval_extended import digest, normalized, public_url
from index_update import fingerprint
from scale_credits import Credits, check_credits, sha

DEMOS = {'https://quotes.toscrape.com/', 'https://books.toscrape.com/'}


def records(path):
    with path.open('rb') as stream:
        while line := stream.readline((2 << 20) + 1):
            if len(line) > 2 << 20:
                raise ValueError('oversize input line')
            yield json.loads(line)


def approved(folder):
    """The caller selects an archive builder's output, never anonymous URL lists."""
    report = json.loads((folder / 'report.json').read_text())
    if 'notices_sha256' in report and 'selected' in report:
        check_credits(folder, sha(folder / 'report.json'))
    for name in ('pages', 'manifest'):
        if sha(folder / (name + '.jsonl')) != report[name + '_sha256']:
            raise ValueError(f'invalid {name} checksum')
    for row, entry in zip(
        records(folder / 'pages.jsonl'), records(folder / 'manifest.jsonl'), strict=True
    ):
        if (
            any(
                not isinstance(entry.get(k), str) or not entry[k].strip()
                for k in ('credit', 'license', 'license_url', 'revision', 'source', 'path', 'changes')
            )
            or any(row[k] != entry[k] for k in ('url', 'title', 'lang'))
            or hashlib.sha256(row['body'].encode()).hexdigest() != entry['body_sha256']
        ):
            raise ValueError('page does not match its attribution')
        yield row, entry


def identity(page):
    if (
        set(page) != {'url', 'title', 'lang', 'body'}
        or not public_url(page['url'])
        or page['lang'] not in {'ja', 'en'}
        or not page['title'].strip()
        or len(page['body'].strip()) < 80
    ):
        raise ValueError('invalid or out-of-scope source page')
    return hashlib.sha256(normalized(page['body']).encode()).digest()


def validate_selection(folder, report, previous):
    """Check the entire transfer, including credits for new and retained pages.

    The source build and its hashes must already be trusted by the caller.
    Verification here catches corruption or mixing files from different runs.
    """
    fields = ('eligible', 'added', 'selected', 'excluded', 'duplicate_url', 'duplicate_body', 'scanned')
    if (
        any(type(report[k]) is not int or report[k] < 0 for k in fields)
        or report['eligible'] < report['added']
        or not report['inputs']
        or not all(re.fullmatch('[0-9a-f]{64}', h) for h in [report['prior_report'], *report['inputs']])
        or report['scanned']
        != sum(report[k] for k in ('duplicate_url', 'duplicate_body', 'excluded', 'eligible'))
        - len(report['removed'])
    ):
        raise ValueError('invalid selection counts or sources')
    if digest(previous) != report['previous'] or set(report['removed']) - previous.keys():
        raise ValueError('wrong baseline')
    for name in ('pages', 'additions', 'manifest'):
        path = folder / (name + '.jsonl')
        if path.is_symlink() or sha(path) != report[name + '_sha256']:
            raise ValueError(f'invalid {name} checksum')

    if report != json.loads((folder / 'report.json').read_text()):
        raise ValueError('report mismatch')
    urls, bodies, actual = set(), set(), {}
    languages, hosts = Counter(), Counter()
    additions = records(folder / 'additions.jsonl')
    new = 0
    for page, _ in approved(folder):
        url, body = page['url'], identity(page)
        if url in urls or body in bodies:
            raise ValueError('duplicate selection')
        urls.add(url)
        bodies.add(body)
        languages[page['lang']] += 1
        hosts[urlsplit(url).hostname] += 1
        actual[url] = {'lang': page['lang'], 'hash': fingerprint(page)}
        if url in previous:
            if previous[url] != actual[url]:
                raise ValueError('prior document changed')
        else:
            if next(additions, None) != page:
                raise ValueError('missing credited addition')
            new += 1
    if (
        next(additions, None) is not None
        or digest(actual) != report['snapshot']
        or new != report['added']
        or previous.keys() - urls != set(report['removed'])
        or len(urls) != report['selected']
        or languages != report['languages']
        or hosts != report['hosts']
    ):
        raise ValueError('selection does not match report')


def prepare(index, prior, folders, output, target):
    if output.is_symlink() or output.exists():
        raise FileExistsError('choose a new candidate directory')
    if not 1 <= target <= 100_000:
        raise ValueError('expected 1..100000 documents')
    inventory = json.loads(index.read_text())
    if not inventory or target <= len(inventory):
        raise ValueError('expected a smaller, verified inventory')
    previous, urls, bodies = set(), set(), set()
    counts = Counter(duplicate_url=0, duplicate_body=0, excluded=0, added=0)
    languages, origins, removed, candidates = Counter(), Counter(), [], []
    with TemporaryDirectory(dir=output.parent) as d:
        path = Path(d)
        credits = Credits(path)
        selected = {}
        with (
            (path / 'pages.jsonl').open('w', encoding='utf-8') as pages,
            (path / 'additions.jsonl').open('w', encoding='utf-8') as additions,
            (path / 'manifest.jsonl').open('w', encoding='utf-8') as sources,
        ):

            def retain(row, entry, source):
                entry = credits.collect(source, entry)
                sources.write(json.dumps(entry, ensure_ascii=False, sort_keys=True) + '\n')
                selected[row['url']] = {'lang': row['lang'], 'hash': fingerprint(row)}
                languages[row['lang']] += 1
                origins[urlsplit(row['url']).hostname] += 1
                line = json.dumps(row, ensure_ascii=False, sort_keys=True) + '\n'
                pages.write(line)
                return line

            removed = sorted(inventory.keys() & DEMOS)
            counts['excluded'] = len(removed)
            for row, entry in approved(prior):
                url, key = row['url'], identity(row)
                if url in previous or inventory.get(url) != {
                    'lang': row['lang'],
                    'hash': fingerprint(row),
                }:
                    raise ValueError('document does not match prior inventory')
                previous.add(url)
                if url in DEMOS:
                    continue
                if key in bodies:
                    raise ValueError('prior inventory contains duplicate content')
                urls.add(url)
                bodies.add(key)
                retain(row, entry, prior)
            if previous - DEMOS != inventory.keys() - DEMOS:
                raise ValueError('incomplete prior inventory')
            scanned = 0
            for folder in folders:
                for row, entry in approved(folder):
                    scanned += 1
                    url, key = row['url'], identity(row)
                    if url in urls:
                        counts['duplicate_url'] += 1
                    elif key in bodies:
                        counts['duplicate_body'] += 1
                    elif urlsplit(url).hostname in ('quotes.toscrape.com', 'books.toscrape.com'):
                        counts['excluded'] += 1
                    else:
                        urls.add(url)
                        bodies.add(key)
                        candidates.append((hashlib.sha256(url.encode()).digest(), row, entry, folder))
            needed = target - sum(languages.values())
            if len(candidates) < needed:
                raise ValueError(f'only {len(candidates)} eligible additions, need {needed}')
            # Select before querying the engine. Relevance labels never enter the sample.
            candidates.sort(key=lambda c: c[0])
            for _, row, entry, folder in candidates[:needed]:
                additions.write(retain(row, entry, folder))
                counts['added'] += 1

        summary = dict(
            counts,
            previous=digest(inventory),
            snapshot=digest(selected),
            prior_report=sha(prior / 'report.json'),
            notices_sha256=credits.hashes,
            scanned=scanned,
            selected=sum(languages.values()),
            eligible=len(candidates),
            languages=languages,
            hosts=origins,
            removed=removed,
            inputs=[sha(f / 'report.json') for f in folders],
            **{
                name + '_sha256': sha(path / (name + '.jsonl'))
                for name in ('pages', 'additions', 'manifest')
            },
        )
        (path / 'report.json').write_text(json.dumps(summary, indent=2, sort_keys=True) + '\n')
        validate_selection(path, summary, inventory)
        path.rename(output)
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--inventory', type=Path, required=True)
    parser.add_argument(
        '--prior', type=Path, required=True, help='credited baseline or previous selection'
    )
    parser.add_argument('--approved', action='append', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--target', type=int, choices=[30_000, 50_000, 100_000], required=True)
    args = parser.parse_args()
    summary = prepare(args.inventory, args.prior, args.approved, args.out, args.target)
    print(json.dumps({'documents': summary['selected'], 'report_sha256': sha(args.out / 'report.json')}))


if __name__ == '__main__':
    main()
