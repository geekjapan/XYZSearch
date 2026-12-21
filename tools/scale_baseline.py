"""Attach credits from the saved #38 manual archives to the in-scope baseline."""

import argparse
import hashlib
import io
import json
import re
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit
from zipfile import ZipFile

from python_docs import BASE, write_archive
from scale_corpus import DEMOS, approved, records
from scale_credits import Credits, sha


def attribution(page, **fields):
    return {
        **{k: page[k] for k in ('url', 'title', 'lang')},
        'body_sha256': hashlib.sha256(page['body'].encode()).hexdigest(),
        'changes': 'Extracted plain text, omitted navigation and markup',
        **fields,
    }


def reference(page, folder, meta):
    host = f'{page["lang"]}.wikipedia.org'
    parts = urlsplit(page['url'])
    if (
        parts.scheme != 'https'
        or parts.netloc != host
        or not parts.path.startswith('/wiki/')
        or page['url'] != meta['url']
        or not re.fullmatch(r'[0-9]+\.html', meta['file'])
    ):
        raise ValueError('unexpected reference')
    path = folder / meta['file']
    if sha(path) != meta['sha256'] or path.stat().st_size > 8 << 20:
        raise ValueError('changed reference')
    text = path.read_text()
    revisions = set(re.findall(r'"wgRevisionId":([1-9][0-9]*)', text))
    if len(revisions) != 1 or 'creativecommons.org/licenses/by-sa/4.0/' not in text:
        raise ValueError('missing revision or credit')
    revision = revisions.pop()
    return attribution(
        page,
        credit='Wikipedia contributors',
        credit_url=f'https://{host}/w/index.php?oldid={revision}',
        license='CC BY-SA 4.0',
        license_url='https://creativecommons.org/licenses/by-sa/4.0/',
        revision=revision,
        source=host,
        path=parts.path,
        html_sha256=meta['sha256'],
    )


def baseline(root, out):
    """Consume local, verified inputs only. Never resolve live links."""
    demo = root / 'demo'
    refs = {row['url']: row for row in json.loads((demo / 'manifest.json').read_text())['inputs']}
    for page in records(root / 'retained.jsonl'):
        if page['url'] not in DEMOS:
            yield page, reference(page, demo, refs[page['url']])

    release = None
    for lang in ('en', 'ja'):
        archive = root / 'archives' / (lang + '.zip')
        stream = io.StringIO()
        _, release = write_archive(archive, lang, stream, release)
        name = 'rights/python-' + lang + '-license.html'
        prefix = 'python-' + release.rsplit('.', 1)[0] + '-docs-html/'
        with ZipFile(archive) as z:
            info = z.getinfo(prefix + 'license.html')
            if info.file_size > 512 * 1024:
                raise ValueError('oversize Python notice')
            out.add(name, z.read(info))
        stream.seek(0)
        for page in map(json.loads, stream):
            yield (
                page,
                attribution(
                    page,
                    credit='Python Software Foundation and contributors',
                    source='Python documentation',
                    revision=release,
                    license='PSF License Agreement',
                    license_url=BASE[lang] + 'license.html',
                    notice=name,
                    path=prefix + page['url'].removeprefix(BASE[lang]),
                ),
            )

    manuals = root / 'official'
    docs = Path(__file__).resolve().parents[1] / 'docs'
    pins = json.loads((docs / 'manual-sources.json').read_text())
    verified = json.loads((docs / 'manual-results.json').read_text())['inputs']
    for kind in ('pages', 'manifest'):
        if sha(manuals / (kind + '.jsonl')) != verified[kind + '_sha256']:
            raise ValueError('manuals differ from verified baseline')
    for row, meta in zip(
        records(manuals / 'pages.jsonl'), records(manuals / 'manifest.jsonl'), strict=True
    ):
        source = meta['source']
        pin = pins[source]
        if pin['sha'] != meta['revision']:
            raise ValueError('unexpected manual revision')
        suffix = 'LICENSE.md' if source in ('mdn_en', 'mdn_ja') else 'LICENSE-MIT'
        notice = f'{source}-{suffix}'
        if suffix == 'LICENSE-MIT':
            path = manuals / notice
            if path.is_symlink() or path.stat().st_size > 16384:
                raise ValueError('invalid manual rights')
            meta.update(
                credit=path.read_text().splitlines()[0],
                license_url=f'https://github.com/{pin["repo"]}/blob/{pin["sha"]}/{suffix}',
                changes='Converted the published manual to plain text',
            )
        yield row, out.collect(manuals, {**meta, 'notice': notice})


def build(root, target):
    if target.exists() or target.is_symlink():
        raise FileExistsError('choose a fresh output directory')
    with TemporaryDirectory(dir=target.parent) as tmp:
        folder = Path(tmp)
        notices = Credits(folder)
        count = 0
        with (
            (folder / 'pages.jsonl').open('x') as pages,
            (folder / 'manifest.jsonl').open('x') as manifest,
        ):
            for row, meta in baseline(root, notices):
                pages.write(json.dumps(row, ensure_ascii=False, sort_keys=True) + '\n')
                manifest.write(json.dumps(meta, ensure_ascii=False, sort_keys=True) + '\n')
                count += 1
        report = {
            'selected': count,
            'notices_sha256': notices.hashes,
            'inputs': {
                name: sha(root / name)
                for name in (
                    'official/report.json',
                    'archives/en.zip',
                    'archives/ja.zip',
                    'demo/manifest.json',
                    'retained.jsonl',
                )
            },
            'pages_sha256': sha(folder / 'pages.jsonl'),
            'manifest_sha256': sha(folder / 'manifest.jsonl'),
        }
        (folder / 'report.json').write_text(json.dumps(report, sort_keys=True, indent=2) + '\n')
        if sum(1 for _ in approved(folder)) != count:
            raise ValueError('missing credits')
        folder.rename(target)
    return count


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('root', type=Path)
    parser.add_argument('out', type=Path)
    args = parser.parse_args()
    print(build(args.root, args.out))
