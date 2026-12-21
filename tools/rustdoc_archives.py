"""Convert pinned, local docs.rs ZIPs to attributable English API documentation."""
import argparse
from collections import Counter
import hashlib
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import stat
import tarfile
from tempfile import TemporaryDirectory
import tomllib
import unicodedata
import zipfile

if __package__:
    from .archive_policy import MAX_BYTES, Robots
    from .manual_archives import restricted_meta
else:
    from archive_policy import MAX_BYTES, Robots
    from manual_archives import restricted_meta

PINS = Path(__file__).resolve().parents[1] / 'docs/rustdoc-sources.json'
MIN_CHARS = 160
KINDS = dict(struct='Struct', enum='Enum', trait='Trait', fn='Function', type='Type Alias', union='Union',
             macro='Macro', attr='Attribute Macro', derive='Derive Macro', constant='Constant', static='Static')
RIGHTS = re.compile(r'(?:LICENSE|COPYRIGHT|NOTICE|AUTHORS|COPYING)(?:[._-][a-zA-Z0-9._-]+)?')
LICENSES = {
    'MIT': ('https://opensource.org/license/mit/',
            ('permission is hereby granted, free of charge', 'in the software',
             'the above copyright notice and this permission notice', 'the software is provided', 'in no event shall')),
    'Apache-2.0': ('https://www.apache.org/licenses/LICENSE-2.0',
                   ('apache license version 2.0', 'grant of copyright license', 'redistribution.',
                    'end of terms and conditions')),
}


def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def checked(path, digest, limit):
    if (not path.is_file() or path.is_symlink() or not 0 < path.stat().st_size <= limit
            or sha(path) != digest):
        raise ValueError(f'{path.name}: missing, oversized or changed input')
    return path


def verify_index(registry, name, pin):
    path = checked(registry / f'{name}.index', pin['index_sha256'], 16 << 20)
    records = map(json.loads, path.read_bytes().splitlines())
    matches = [row for row in records if row['vers'] == pin['version']]
    if (len(matches) != 1 or matches[0]['name'] != name or matches[0]['yanked'] is not False
            or matches[0]['cksum'] != pin['crate_sha256']):
        raise ValueError(f'{name}: missing, yanked or mismatched registry record')


def unsafe(path):
    return ':' in path or '\\' in path or bool({'', '.', '..'}.intersection(path.split('/')))


def package(path, name, pin, destination):
    """Check the package and preserve its notices without unpacking source files."""
    files, notices, metadata, size = set(), {}, {}, 0
    with tarfile.open(path, 'r|gz') as archive:
        for member in archive:
            root, _, suffix = member.name.partition('/')
            size += member.size
            if (root != path.stem or unsafe(suffix) or not member.isfile() or suffix in files
                    or len(files) >= 100_000 or size > 512 << 20):
                raise ValueError(f'{name}: unsafe or oversized package')
            files.add(suffix)
            if suffix == 'Cargo.toml' or RIGHTS.fullmatch(suffix.rsplit('/', 1)[-1]):
                if not 0 < member.size <= 1 << 20:
                    raise ValueError(f'{name}: invalid metadata size')
                data = archive.extractfile(member).read()
                if suffix == 'Cargo.toml':
                    metadata = tomllib.loads(data.decode('utf-8'))
                else:
                    notices[suffix] = data
    package_info = metadata.get('package', {})
    license_id = pin['license']
    if (package_info.get('name') != name or package_info.get('version') != pin['version']
            or license_id not in LICENSES or not pin['credit'].strip()
            or license_id not in package_info.get('license', '').split(' OR ')):
        raise ValueError(f'{name}: package identity or license mismatch')
    _, required = LICENSES[license_id]
    texts = [' '.join(data.decode('utf-8').lower().split())
             for filename, data in notices.items() if filename.startswith('LICENSE')]
    if not any(all(clause in text for clause in required) for text in texts):
        raise ValueError(f'{name}: license text missing')
    for filename, data in notices.items():
        notice = destination / filename
        notice.parent.mkdir(parents=True, exist_ok=True)
        notice.write_bytes(data)
    lib = metadata.get('lib', {})
    return lib.get('name', name.replace('-', '_')), files


class Rustdoc(HTMLParser):
    """Read the default target's own description, fields, variants and methods."""
    SECTION = re.compile(rb"""<h2\b(?=[^>]*section-header)[^>]*\bid=["']([^"']+)["']""")
    KEEP = {b'fields', b'variants', b'implementations', b'required-methods', b'provided-methods',
            b'required-associated-types', b'provided-associated-types', b'required-associated-consts',
            b'provided-associated-consts'}
    LABEL = re.compile(r'(?:structfield|method|tymethod|variant(?:\.\w+\.field)?|associatedconstant|'
                       r'associatedtype)\.([A-Za-z_]\w*)(?:-[0-9]+)?', re.ASCII)
    OMIT = {'pre', 'script', 'style', 'template', 'noscript', 'iframe', 'svg', 'nav', 'button',
            'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'table'}

    def __init__(self):
        super().__init__()
        self.title = self.heading = ''
        self.in_heading = False
        self.text = []
        self.blocks = {}
        self.label = ''
        self.ignored = []
        self.in_title = False
        self.depth = 0
        self.references = None
        self.restricted = False
        self.language = self.generator = self.library = self.root_path = self.source = ''
        self.main = False
        self.anchors = []

    def read(self, raw, filename):
        head, header_end, body = raw.partition(b'</head>')
        before, start, main = body.partition(b'<main>')
        if not header_end or not start or b'<meta' in body.lower():
            return
        for section in self.SECTION.finditer(main):
            if section[1] not in self.KEEP or filename.startswith(('index.', 'type.')):
                main = main[:section.start()]
                break
        self.feed((head + header_end + before + start + main).decode('utf-8'))
        self.close()

    def metadata(self, fields):
        meta = {k: (v or '').lower().strip() for k, v in fields.items()}
        if meta.get('name') == 'generator':
            self.generator = meta.get('content')
        elif meta.get('name') == 'rustdoc-vars':
            self.library = fields.get('data-current-crate')
            self.root_path = fields.get('data-root-path')
        if restricted_meta(fields):
            self.restricted = True

    def handle_starttag(self, tag, attrs):
        fields = dict(attrs)
        if not self.main and 'data-nosnippet' in fields:
            self.restricted = True
        if tag == 'html':
            self.language = fields.get('lang')
        elif tag == 'section' and fields.get('id') == 'main-content':
            self.main = True
        elif self.main and tag == 'a' and 'src' in (fields.get('class') or '').split():
            href = fields.get('href') or ''
            if fields['class'] == 'src' and not self.anchors:
                self.source = href
            self.anchors.append(href)
        elif tag == 'meta':
            self.metadata(fields)
        if tag == 'title':
            self.in_title = True
        elif tag == 'h1' and self.main:
            self.in_heading = True
        elif tag == 'button':
            self.in_heading = False
        if not self.main or tag in {'img', 'wbr', 'input', 'hr', 'meta', 'link'}:
            return
        if self.ignored:
            if tag == self.ignored[-1]:
                self.ignored.append(tag)
            return
        classes = set((fields.get('class') or '').split())
        if self.depth and tag in {'h2', 'h3', 'h4', 'h5', 'h6'}:
            refs = re.fullmatch('references(?:-[0-9]+)?', fields.get('id') or '')
            self.references = len(self.text) if refs else None
        if not self.depth and tag in {'span', 'section', 'h2'} and 'id' in fields:
            label = self.LABEL.fullmatch(fields['id'] or '')
            self.label = label[1] if label else ''
        if (tag in self.OMIT or classes & {'example-wrap', 'non-exhaustive', 'doc-anchor', 'tooltip'}
                or 'hidden' in fields or 'data-nosnippet' in fields or fields.get('aria-hidden') == 'true'
                or re.search(r'display:\s*none|visibility:\s*hidden', fields.get('style') or '', re.I)):
            self.ignored.append(tag)
        elif tag == 'div' and (self.depth or classes == {'docblock'}):
            self.depth += 1
        elif self.depth and tag in {'p', 'br', 'li', 'dd', 'dt'}:
            self.text.append(' ')

    def handle_data(self, data):
        if self.in_title:
            self.title += data
        if self.in_heading:
            self.heading += data
        if self.lasttag == 'script' and re.search(r'\blocation(?:\.replace\(|\.assign\(|(?:\.href)?\s*=)', data):
            self.restricted = True
        if self.depth and not self.ignored:
            self.text.append(data)

    def handle_endtag(self, tag):
        if tag == 'title':
            self.in_title = False
        if tag == 'h1':
            self.in_heading = False
        if self.ignored:
            if tag == self.ignored[-1]:
                self.ignored.pop()
            return
        if tag == 'div' and self.depth:
            self.depth -= 1
            if not self.depth:
                block = ' '.join(''.join(self.text[:self.references]).split())
                if block:
                    label = '' if block.partition(' ')[0] == self.label else self.label
                    self.blocks.setdefault(block, label)
                self.label = ''
                self.references = None
                self.text.clear()
        if tag == 'main':
            self.main = False


def expected_titles(path, lib):
    *modules, filename = path.split('/')
    if (not modules or modules[0] != lib or 'changelog' in modules
            or not all(re.fullmatch(r'[A-Za-z_]\w*', part, re.ASCII) for part in modules)):
        return None
    parent = '::'.join(modules)
    if filename == 'index.html':
        kind = 'Crate' if len(modules) == 1 else 'Module'
        return f'{parent} - Rust', f'{kind} {modules[-1]}'
    item = re.fullmatch(r'([a-z]+)\.([A-Za-z_]\w*)\.html', filename, re.ASCII)
    if item and item[1] in KINDS:
        return f'{item[2]} in {parent} - Rust', f'{KINDS[item[1]]} {item[2]}'
    return None


def local_source(parser, lib, path, files, items):
    prefix = '../' * path.count('/')
    if (parser.restricted or parser.language != 'en' or parser.generator != 'rustdoc'
            or parser.library != lib or parser.root_path != prefix or not parser.source.startswith(prefix)):
        return None
    primary = None
    for anchor in parser.anchors:
        link = anchor.removeprefix(prefix)
        match = re.fullmatch(r'src/([A-Za-z0-9_]+)/([\w/-]+\.rs)\.html#[0-9]+(?:-[0-9]+)?', link, re.ASCII)
        if (not anchor.startswith(prefix) or not match or match[1] != lib
                or link.partition('#')[0] not in items or f'src/{match[2]}' not in files):
            return None
        if anchor == parser.source:
            primary = f'src/{match[2]}'
    return primary


def members(docs):
    items = docs.infolist()
    paths = {}
    if len(items) > 150_000 or sum(item.file_size for item in items) > 2 << 30:
        raise ValueError('oversized rustdoc ZIP')
    for item in items:
        path = item.filename
        if (path != item.orig_filename or unsafe(path) or path in paths or item.flag_bits & 1
                or stat.S_IFMT(item.external_attr >> 16) not in {0, stat.S_IFREG}):
            raise ValueError('unsafe or duplicate rustdoc ZIP member')
        paths[path] = item
    return paths


def entries(root, registry, name, pin, target, robots, rejected):
    if (not re.fullmatch('[a-z][a-z0-9_-]{2,48}', name)
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', pin['version'])):
        raise ValueError('invalid crate name or version')
    verify_index(registry, name, pin)
    version = pin['version']
    stem = f'{name}-{version}'
    download = f'https://docs.rs/crate/{name}/{version}/download'
    if not robots.allowed(download):
        raise ValueError(f'{name}: download disallowed or policy unverified')
    crate = checked(root / f'{stem}.crate', pin['crate_sha256'], 48 << 20)
    archive = checked(root / f'{stem}.zip', pin['zip_sha256'], 140 << 20)
    lib, files = package(crate, name, pin, target / 'licenses' / stem)
    with zipfile.ZipFile(archive) as docs:
        items = members(docs)
        for path, item in sorted(items.items()):
            titles = expected_titles(path, lib)
            if not titles:
                continue
            if item.file_size > 2 << 20:
                rejected['oversize_html'] += 1
                continue
            url = f'https://docs.rs/{name}/{version}/{path}'
            if not robots.allowed(url):
                rejected['disallowed'] += 1
                continue
            parser = Rustdoc()
            raw = docs.read(item)
            parser.read(raw, path.rsplit('/', 1)[1])
            source = local_source(parser, lib, path, files, items)
            if (not source or (parser.title, parser.heading.strip()) != titles
                    or source.startswith('src/auto/')):
                rejected['unverified_or_generated'] += 1
                continue
            entry = dict(url=url, title=parser.title, lang='en', source=name, revision=version, path=path,
                         archive_url=download, credit=pin['credit'], license=pin['license'],
                         license_url=LICENSES[pin['license']][0], license_dir=f'licenses/{stem}',
                         source_path=source,
                         html_sha256=hashlib.sha256(raw).hexdigest(),
                         changes='Plain text excerpts. Omitted markup, code examples and repetitive sections.')
            yield entry, parser.blocks


def normalized(text):
    return ' '.join(unicodedata.normalize('NFKC', text).casefold().split())


def template(block):
    return normalized(re.sub(r'\b(?:\w+(?:::\w+)+|\w*[A-Z_0-9]\w*)\b', '#', block))


def sentences(block):
    return re.split(r'(?<=[.!?])\s+', block)


def select(candidates, rejected):
    """Exclude shared wording from the minimum, keeping context within accepted blocks."""
    distinct, frequency = {}, Counter()
    for entry, blocks in candidates:
        key = normalized(' '.join(blocks))
        if not MIN_CHARS <= len(key) <= 100_000:
            rejected['length'] += 1
        elif key in distinct:
            rejected['duplicate_body'] += 1
        else:
            distinct[key] = entry, blocks
            frequency.update(template(s) for block in blocks for s in sentences(block))
    seen, templates = set(), set()
    for entry, blocks in distinct.values():
        kept, distinctive = [], []
        for block in blocks:
            if block.startswith(('GLib type:', 'A builder-pattern type to construct', 'Automatically generated ')):
                continue
            unique = [s for s in sentences(block) if frequency[template(s)] < 4]
            if unique:
                kept.append(block)
                distinctive.extend(unique)
        key = normalized(' '.join(kept))
        prose = re.sub(r'https?://\S+', '', normalized(' '.join(distinctive)))
        if len(prose) < MIN_CHARS or len(re.findall(r'\b[A-Za-z]{2,}\b', prose)) < 24:
            rejected['insufficient_prose'] += 1
            continue
        signature = template(' '.join(kept))
        if key in seen or signature in templates:
            rejected['duplicate_body_or_template'] += 1
            continue
        seen.add(key)
        templates.add(signature)
        body = '\n'.join(text for block in kept for text in (blocks[block], block) if text)
        entry['body_sha256'] = hashlib.sha256(body.encode()).hexdigest()
        yield dict(url=entry['url'], title=entry['title'], lang='en', body=body), entry


def build(root, registry, out, *, pins=PINS):
    if out.exists():
        raise FileExistsError('choose a new output directory')
    sources = json.loads(pins.read_text(encoding='utf-8'))
    policy = checked(root / 'docs.rs.robots', sources['docs_rs_robots_sha256'], MAX_BYTES)
    robots = Robots(policy.read_bytes().decode('utf-8'))
    counts, rejected = Counter(), Counter()
    with TemporaryDirectory(dir=out.parent) as work:
        target = Path(work)
        with ((target / 'pages.jsonl').open('w', encoding='utf-8') as pages,
              (target / 'manifest.jsonl').open('w', encoding='utf-8') as manifest):
            candidates = (row for name, pin in sorted(sources['crates'].items())
                          for row in entries(root, registry, name, pin, target, robots, rejected))
            for page, entry in select(candidates, rejected):
                pages.write(json.dumps(page, sort_keys=True, ensure_ascii=False) + '\n')
                manifest.write(json.dumps(entry, sort_keys=True, ensure_ascii=False) + '\n')
                counts[entry['source']] += 1
        notices = {str(p.relative_to(target)): sha(p) for p in (target / 'licenses').rglob('*') if p.is_file()}
        report = dict(urls=sum(counts.values()), sources=counts, rejected=rejected, notices_sha256=notices,
                      pins_sha256=sha(pins), pages_sha256=sha(target / 'pages.jsonl'),
                      manifest_sha256=sha(target / 'manifest.jsonl'))
        (target / 'report.json').write_text(json.dumps(report, indent=2, sort_keys=True) + '\n')
        target.rename(out)
    return report


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('archives', type=Path, help='directory of ZIPs, .crate files and docs.rs.robots')
    cli.add_argument('registry', type=Path, help='directory of saved crates.io index files')
    cli.add_argument('out', type=Path, help='new directory for documents, provenance and notices')
    args = cli.parse_args()
    print(json.dumps(build(args.archives, args.registry, args.out), indent=2, sort_keys=True))
