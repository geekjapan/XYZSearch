"""Build an offline index import from pinned Linux and Kubernetes documentation."""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import tarfile
import tempfile
from typing import NamedTuple
from urllib.parse import urlsplit
import xml.etree.ElementTree as ET
import zlib

if __package__:
    from .archive_policy import Robots
    from .manual_archives import digest, hidden, line, prose
else:
    from archive_policy import Robots
    from manual_archives import digest, hidden, line, prose


PINS = Path(__file__).resolve().parents[1] / 'docs/system-sources.json'
KUBE = {'en': 'https://kubernetes.io/docs/', 'ja': 'https://kubernetes.io/ja/docs/'}
MAN = 'https://man7.org/linux/man-pages/'


class Page(NamedTuple):
    url: str
    title: str
    lang: str
    body: str
    license: str


def bounded(path, limit):
    if not path.is_file() or path.stat().st_size > limit:
        raise ValueError(f'missing or oversized input {path.name}')
    return path.read_bytes()


def policy(root, host, hashes):
    path = root / f'{host}.robots'
    missing = root / f'{host}.robots.404'
    if missing.exists():
        if path.exists() or bounded(missing, 4) != b'404\n':
            raise ValueError(f'ambiguous policy for {host}')
        hashes[missing.name] = digest(missing)
        return Robots('User-agent: *\nAllow: /')
    text = bounded(path, 500 << 10).decode()
    hashes[path.name] = digest(path)
    return Robots(text)


def members(root, pin, pattern, target):
    path = root / pin['archive']
    if path.stat().st_size > 512 << 20 or digest(path) != pin['archive_sha256']:
        raise ValueError(f'invalid archive {path.name}')
    licenses = set(pin['licenses'].values())
    seen = set()
    total = 0
    with tarfile.open(path, 'r|*') as archive:
        for number, entry in enumerate(archive):
            total += entry.size
            if number >= 125000 or total > 2 << 30:
                raise ValueError('oversized archive')
            prefix, _, name = entry.name.partition('/')
            if (prefix != pin['root'] or '\\' in name or name.startswith('/')
                    or {'.', '..'} & set(name.split('/'))):
                raise ValueError('invalid archive path')
            if not entry.isfile() or (name not in licenses and not re.fullmatch(pattern, name)):
                continue
            if name in seen or entry.size > 1 << 20:
                raise ValueError('duplicate or oversized member')
            seen.add(name)
            data = archive.extractfile(entry).read()
            if name in licenses:
                dest = target / name
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(data)
            else:
                yield name, data.decode().replace('\r\n', '\n')
    if not licenses <= seen:
        raise ValueError('missing license')


def kube_urls(inputs, _pin):
    urls = set()
    for lang, prefix in KUBE.items():
        data = inputs[f'{lang}.sitemap.xml']
        if b'<!DOCTYPE' in data.upper():
            raise ValueError('unexpected sitemap doctype')
        listed = {node.text for node in ET.fromstring(data.decode()).findall('./{*}url/{*}loc')
                  if node.text and node.text.startswith(prefix)}
        if not listed:
            raise ValueError(f'missing {lang} docs sitemap')
        urls.update(listed)
    return urls


def kube_page(name, text, published):
    _, lang, _, path = name.split('/', 3)
    stem = path[:-3]
    if stem.rpartition('/')[2] in ('_index', 'index'):
        stem = stem.rpartition('/')[0]
    url = KUBE[lang] + (stem.lower() + '/' if stem else '')
    if url not in published:
        return 'not_published'
    if stem.split('/')[0] in ('test', 'contribute', 'doc-contributor-tools'):
        return 'out_of_scope'
    if text.startswith('---\n'):
        meta, end, body = text[4:].partition('\n---\n')
        title = re.search(r'(?m)^title: +(.+)$', meta)
        if (not end or not title
                or re.search(r'(?mi)^(draft|headless|noindex|redirect|_build|slug|url|sitemap|removed):', meta)):
            return 'unsupported_metadata'
        heading = title[1].strip().strip('"\'')
    elif (text.startswith('<!--\nThe file is auto-generated from the Go source code')
          and re.fullmatch(r'reference/setup-tools/kubeadm/generated/(?:kubeadm[_.a-z0-9-]*/)*kubeadm[_.a-z0-9-]*', stem)):
        heading = stem.split('/')[-1].replace('_', ' ')
        body = re.sub(r'(?m)^ +[┌│└].*$', '', text)
    else:
        return 'unsupported_metadata'
    body = re.sub(r'\{\{<\s*glossary_tooltip\s+[^>]*?\btext="([^"]+)"[^>]*>\}\}', r'\1', body)
    body = re.sub(r'(?s)\{\{[<%].*?[>%]\}\}', '', body)
    body = re.sub(r'(?m)^[| :\t-]{3,}$', '', body)
    body = re.sub(r'\{#[\w.-]+\}', '', body)
    body = re.sub(r'(?<!\w)_([^_\n]+)_(?!\w)', r'\1', body)
    return Page(url, heading, lang, ' '.join(prose(body).replace('|', ' ').split()), 'CC-BY-4.0')


def kernel_urls(inputs, pin):
    header = ('# Sphinx inventory version 2\n# Project: The Linux Kernel\n'
              f'# Version: {pin["release"]}\n'
              '# The remainder of this file is compressed using zlib.\n').encode()
    inventory = inputs['objects.inv']
    if not inventory.startswith(header):
        raise ValueError('unmatched kernel inventory')
    stream = zlib.decompressobj()
    data = stream.decompress(inventory[len(header):], 16 << 20)
    if not stream.eof or stream.unused_data:
        raise ValueError('oversized or invalid kernel inventory')
    published = {}
    for entry in data.decode().splitlines():
        row = re.fullmatch(r'([\w./+-]+) std:doc -?\d+ \1\.html (.+)', entry)
        if row:
            published[row[1]] = row[2]
    if not published:
        raise ValueError('empty kernel inventory')
    return published


def rst_prose(text):
    parts = []
    skip_indent = None
    for line in text.expandtabs().splitlines():
        value = line.strip()
        if not value:
            continue
        indent = len(line) - len(line.lstrip())
        if skip_indent is not None and indent > skip_indent:
            continue
        skip_indent = None
        if value == '..' or value.startswith('.. ') or re.match(r'^:[\w -]+:(?:\s|$)', value):
            if not re.match(r'\.\. (?:note|warning|important|tip)::', value):
                skip_indent = indent
            continue
        if value.endswith('::'):
            skip_indent = indent
            value = value[:-1]
        if not re.search(r'\w', value):
            continue
        parts.append(value)
    body = ' '.join(parts)
    body = re.sub(r':[\w:-]+:(?=`)', '', body)
    body = re.sub(r'`([^`]+?)\s*<[^>`]+>`_?', r'\1', body)
    return ' '.join(body.translate(str.maketrans('|', ' ', '`*')).split())


def kernel_page(name, text, published):
    stem = name[len('Documentation/'):-4]
    ja = stem.startswith('translations/ja_JP/')
    if stem.startswith('translations/') and not ja:
        return 'out_of_scope'
    if stem not in published:
        return 'not_published'
    if stem.startswith('translations/ja_JP/disclaimer'):
        return 'out_of_scope'
    spdx = re.match(r'\.\. SPDX-License-Identifier: ([^\n]+)', text)
    if not spdx:
        return 'unsupported_license'
    expression = spdx[1].strip()
    if expression.startswith('(') and expression.endswith(')'):
        expression = expression[1:-1]
    if not re.fullmatch(r'[\w.+-]+(?: OR [\w.+-]+)*', expression):
        return 'unsupported_license'
    choices = expression.split(' OR ')
    aliases = {'GPL-2.0': 'GPL-2.0-only', 'GPL-2.0+': 'GPL-2.0-or-later'}
    options = [aliases.get(item, item) for item in choices]
    license_id = next((item for item in options if item.startswith('GPL-')), options[-1])
    body = rst_prose(text)
    if re.search(r'Literal include of \S+\.$', body) or not re.search(r'[。.!?](?:\s|$)', body):
        return 'insufficient_prose'
    return Page(f'https://docs.kernel.org/{stem}.html', published[stem], 'ja' if ja else 'en', body, license_id)


def man_urls(inputs, pin):
    index = inputs['man-index.html'].decode()
    project = pin['project']
    if project == 'man-pages' and f'Tarball: {pin["root"]}.tar.gz' not in index:
        raise ValueError('unmatched man-pages release')
    section = index.partition(f'<a id="{project}"></a>')[2]
    block, end, _ = section.partition('</pre>')
    if not end or hidden(index, follow_links=True):
        raise ValueError('unconfirmed manual index')
    urls = {MAN + match for match in re.findall(r'<a href="(man[1-9]/[\w@.+:-]+\.html)">', block)}
    if not urls:
        raise ValueError('missing manual project')
    return urls


def roff_prose(text):
    lines = []
    skipping = True
    block = None
    blocks = {'.nf': '.fi', '.EX': '.EE', '.TS': '.TE', '.SY': '.YS'}
    for raw in text.splitlines():
        line = raw.partition(r'\"')[0].strip()
        command, _, args = line.partition(' ')
        if command == '.SH':
            section = args.strip('"')
            skipping = section in ('SYNOPSIS', 'EXAMPLES', 'SEE ALSO', 'AUTHORS', 'COPYRIGHT')
            block = None
            line = section if section != 'NAME' else ''
        elif block:
            if command == block:
                block = None
            continue
        elif command in blocks:
            block = blocks[command]
            continue
        elif command in ('.B', '.I', '.SS'):
            line = args.strip('"')
        elif re.fullmatch(r'\.[BRI]{2}', command):
            line = ''.join(piece.strip('"') for piece in re.findall(r'"[^"]*"|\S+', args))
        elif line.startswith(('.', "'")):
            continue
        if not skipping and line:
            lines.append(line)
    body = ' '.join(lines).replace('\\c ', '')
    body = re.sub(r'\\(?:f(?:\[\w*\]|\(\w\w|\w)|[&/%:|])', '', body)
    body = re.sub(r'\\(?:\[\w+\]|\(\w\w|[~ 0])', ' ', body)
    return ' '.join(body.replace(r'\-', '-').split())


def man_page(name, text, published):
    filename = name.split('/')[-1]
    command, _, section = filename.rpartition('.')
    url = f'{MAN}man{section[0]}/{filename}.html'
    if url not in published:
        return 'not_published'
    header, marker, body = text.partition('.TH ')
    if not marker:
        return 'alias' if text.strip().startswith('.so ') else 'unsupported_metadata'
    ids = re.findall(r'(?m)^\.\\\" SPDX-License-Identifier: (\S+)$', header)
    if len(ids) != 1:
        return 'unsupported_license'
    fields = body.partition('\n')[0].replace(r'\-', '-').replace('"', '').split()
    if len(fields) < 2 or fields[0].lower() != command.lower() or fields[1] != section:
        return 'unsupported_metadata'
    plain = roff_prose(body)
    if 'DESCRIPTION [To be documented]' in plain:
        return 'insufficient_prose'
    return Page(url, f'{command}({section})', 'en', plain, ids[0])


def systemd_page(name, text, published):
    start = re.search(r'<refentry(?:\s|>)', text)
    if not start:
        return 'not_a_manual'
    ids = re.findall(r'SPDX-License-Identifier: ([\w.+-]+)', text[:start.start()])
    if ids != ['LGPL-2.1-or-later']:
        return 'unsupported_license'
    xml = text[start.start():]
    if re.search(r'<!DOCTYPE|<!ENTITY', xml):
        return 'unsupported_metadata'
    xml = re.sub(r'&(?!(?:lt|gt|amp|quot|apos);)[\w.-]+;', '', xml)
    root = ET.fromstring(xml)
    command = root.findtext('refmeta/refentrytitle')
    section = root.findtext('refmeta/manvolnum')
    if name != f'man/{command}.xml' or not re.fullmatch('[1-9]', section or ''):
        return 'unsupported_metadata'
    url = f'{MAN}man{section}/{command}.{section}.html'
    if url not in published:
        return 'not_published'
    for cite in root.iter('citerefentry'):
        label = cite.findtext('refentrytitle', '')
        volume = cite.findtext('manvolnum', '')
        cite[:] = []
        cite.text = f'{label}({volume})'
    parts = [''.join(node.itertext()) for node in root.findall('refnamediv/refpurpose')]
    for section_node in root.findall('refsect1'):
        if section_node.findtext('title', '').casefold() in ('see also', 'examples'):
            continue
        for node in section_node.iter():
            if node.tag in ('title', 'term', 'para'):
                parts.append(''.join(node.itertext()))
    return Page(url, f'{command}({section})', 'en', ' '.join(' '.join(parts).split()), ids[0])


def credit(pin, text):
    names = re.findall(r'(?im)^(?:\.\. |\.\\\" | +)?(:authors?: .+|copyright .+)$', text[:4096])
    notices = (re.sub(r'\s*<[^<>]*@[^<>]*>', '', name).strip() for name in names)
    return ' / '.join(dict.fromkeys([pin['credit'], *notices]))


READERS = {
    'kubernetes': (r'content/(en|ja)/docs/[a-zA-Z0-9_./-]+\.md', kube_urls, kube_page),
    'linux': (r'Documentation/[\w./+-]+\.rst', kernel_urls, kernel_page),
    'man-pages': (r'man/man([1-9][a-z]*)/[\w.+-]+\.\1', man_urls, man_page),
    'systemd': (r'man/[\w@.+:-]+\.xml', man_urls, systemd_page),
}


def collect(root, target, pins):
    hashes = {}
    policies = {}
    sources = {}
    rows = {}
    bodies = set()
    for source, pin in pins.items():
        pattern, inventory, parse = READERS[source]
        for url in [pin['url'], *pin['publication'].values()]:
            host = urlsplit(url).netloc
            if host not in policies:
                policies[host] = policy(root, host, hashes)
            if not policies[host].allowed(url):
                raise ValueError(f'disallowed input {url}')
        inputs = {name: bounded(root / name, 8 << 20) for name in pin['publication']}
        hashes.update({name: hashlib.sha256(data).hexdigest() for name, data in inputs.items()})
        hashes[pin['archive']] = pin['archive_sha256']
        published = inventory(inputs, pin)
        counts = Counter()
        for name, text in members(root, pin, pattern, target / 'licenses' / source):
            page = parse(name, text, published)
            if isinstance(page, str):
                counts[page] += 1
                continue
            url, title, lang, body, license_id = page
            if not policies[urlsplit(url).netloc].allowed(url):
                counts['robots_denied'] += 1
                continue
            if not title or len(body) < 80 or (lang == 'ja' and not re.search('[ぁ-んァ-ン一-龠]', body)):
                counts['insufficient_prose'] += 1
                continue
            if license_id not in pin['licenses']:
                counts['unsupported_license'] += 1
                continue
            sha = hashlib.sha256(body.encode()).hexdigest()
            if url in rows or sha in bodies:
                counts['duplicate_url' if url in rows else 'duplicate_body'] += 1
                continue
            bodies.add(sha)
            counts['accepted_' + lang] += 1
            common = dict(url=url, title=title, lang=lang)
            license_url = ('https://creativecommons.org/licenses/by/4.0/' if license_id == 'CC-BY-4.0'
                           else f'https://spdx.org/licenses/{license_id}.html')
            record = dict(common, source=source, revision=pin['revision'], path=name,
                          body_sha256=sha, credit=credit(pin, text), license=license_id,
                          license_url=license_url, changes=pin['changes'])
            rows[url] = (dict(common, body=body), record)
        sources[source] = dict(counts)
    with ((target / 'pages.jsonl').open('w', encoding='utf-8') as pages,
          (target / 'manifest.jsonl').open('w', encoding='utf-8') as manifest):
        for url in sorted(rows):
            page, record = rows[url]
            pages.write(line(page))
            manifest.write(line(record))
    notices = {str(path.relative_to(target)): digest(path) for path in (target / 'licenses').rglob('*')
               if path.is_file()}
    return dict(sources=sources, urls=len(rows), inputs_sha256=hashes, notices_sha256=notices,
                pages_sha256=digest(target / 'pages.jsonl'), manifest_sha256=digest(target / 'manifest.jsonl'))


def build(root, target):
    if target.exists():
        raise FileExistsError(target)
    target.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
        stage = Path(tmp)
        result = collect(root, stage, json.loads(PINS.read_text()))
        (stage / 'report.json').write_text(json.dumps(result, sort_keys=True, indent=2) + '\n')
        stage.rename(target)
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('inputs', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    print(json.dumps(build(args.inputs, args.output), indent=2))
