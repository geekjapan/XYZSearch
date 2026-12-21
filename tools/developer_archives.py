"""Build a local XYZSearch candidate from pinned archives and public URL lists."""

import argparse
import ast
from collections import Counter
import hashlib
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import stat
import tarfile
import xml.etree.ElementTree as ET
from urllib.parse import urlsplit
from zipfile import ZipFile
import zlib

if __package__:
    from .archive_policy import Robots
    from .manual_archives import digest, hidden, line, prose
else:
    from archive_policy import Robots
    from manual_archives import digest, hidden, line, prose


PINS = Path(__file__).resolve().parents[1] / 'docs/developer-sources.json'
MAX_CATALOG = 12 << 20


def allowed(policies, url):
    host = urlsplit(url).hostname
    if host not in policies:
        raise ValueError(f'Missing robots file for {host}')
    return policies[host] is None or policies[host].allowed(url)


def verify_inputs(root, files):
    policies = {}
    for name, pin in files.items():
        path = root / name
        limit = 192 << 20 if name.endswith(('.zip', '.tar.gz')) else MAX_CATALOG
        if (path.is_symlink() or not path.is_file() or path.stat().st_size > limit
                or digest(path) != pin['sha256']):
            raise ValueError(f'Unexpected size, type or checksum for {name}')
        if name.endswith('.robots'):
            host = name.removesuffix('.robots')
            if pin['url'] != f'https://{host}/robots.txt' or pin['status'] not in (200, 404):
                raise ValueError(f'Unverified robots file {name}')
            policies[host] = None if pin['status'] == 404 else Robots(path.read_text())
    for name, pin in files.items():
        if not name.endswith('.robots'):
            for url in [pin['url'], *pin.get('redirects', [])]:
                if not allowed(policies, url):
                    raise ValueError(f'Blocked input URL {url}')
    return policies


def documents(path, source, matches):
    zipped = path.suffix == '.zip'
    prefix = source['root']
    with ZipFile(path) if zipped else tarfile.open(path, 'r|gz') as archive:
        total = 0
        seen = set()
        for number, member in enumerate(archive.infolist() if zipped else archive):
            if zipped:
                name, size = member.filename, member.file_size
                regular = stat.S_IFMT(member.external_attr >> 16) in (0, stat.S_IFREG)
            else:
                name, size, regular = member.name, member.size, member.isfile()
            total += size
            if number >= 100000 or total > 768 << 20:
                raise ValueError('Oversized archive')
            if (not (name + '/').startswith(prefix) or name.startswith('/') or '\\' in name
                    or '..' in name.split('/') or name in seen):
                raise ValueError(f'Invalid or duplicate archive entry {name}')
            seen.add(name)
            name = name.removeprefix(prefix)
            if not matches(name):
                continue
            if not regular:
                raise ValueError(f'Non-regular document {name}')
            if size > (8 if source['reader'] == 'gir' else 2) << 20:
                raise ValueError(f'Oversized document {name}')
            data = archive.read(member) if zipped else archive.extractfile(member).read()
            yield name, data.decode('utf-8')


class Text(HTMLParser):
    SKIP = {'script', 'style', 'template', 'noscript', 'pre', 'nav', 'aside', 'header', 'footer', 'svg', 'h1'}
    OMIT = {'headerlink', 'viewcode-link', 'sig', 'prename', 'navheader', 'navfooter', 'toctree-wrapper'}
    VOID = {'area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'param', 'source', 'track', 'wbr'}

    def __init__(self):
        super().__init__()
        self.hidden = []
        self.words = []

    def handle_starttag(self, tag, attrs):
        if tag in self.VOID:
            return
        attrs = dict(attrs)
        if (self.hidden or tag in self.SKIP or 'hidden' in attrs or attrs.get('aria-hidden') == 'true'
                or self.OMIT.intersection(attrs.get('class', '').split())
                or re.search(r'(display\s*:\s*none|visibility\s*:\s*hidden)', attrs.get('style', ''), re.I)):
            self.hidden.append(tag)

    def handle_endtag(self, tag):
        if self.hidden and tag == self.hidden[-1]:
            self.hidden.pop()

    def handle_data(self, text):
        if not self.hidden:
            self.words.append(text)


def html_text(page):
    parser = Text()
    parser.feed(page)
    parser.close()
    return ' '.join(' '.join(parser.words).split())


def inventory(path):
    data = path.read_bytes()
    if not data.startswith(b'# Sphinx inventory version 2\n'):
        raise ValueError('Invalid Sphinx inventory')
    packed = data.split(b'\n', 4)[-1]
    decoder = zlib.decompressobj()
    contents = decoder.decompress(packed, MAX_CATALOG + 1)
    if len(contents) > MAX_CATALOG or not decoder.eof or decoder.unused_data:
        raise ValueError('Truncated or oversized Sphinx inventory')
    return {stem: (suffix, title) for stem, suffix, title in re.findall(
        r'(?m)^(\S+) std:doc -?\d+ (\S+) (.+)$', contents.decode())}


def sphinx(root, source, counts):
    published = inventory(root / source['catalog'])
    counts['published'] = len(published)
    scope = tuple(source['scope'])
    for name, page in documents(root / source['archive'], source, lambda n: n.endswith('.html')):
        stem = name.removesuffix('.html')
        if not name.startswith(scope):
            counts['outside_scope'] += 1
            continue
        if stem not in published:
            counts['unpublished'] += 1
            continue
        suffix, title = published[stem]
        if source['reader'] == 'django':
            article = re.search(r'(?s)<section\b[^>]*>(.*)</section>', page.partition('id="yui-main"')[2])
        else:
            article = re.search(r'(?s)<article\b[^>]*>(.*?)</article>', page)
        if not article or hidden(page):
            counts['hidden_or_invalid'] += 1
            continue
        body = html_text(article[1])
        if source['lang'] == 'ja' and len(re.findall('[ぁ-んァ-ン一-龠]', body)) * 5 < len(body):
            counts['mostly_untranslated'] += 1
            continue
        yield name, suffix, title, body


def sitemap(root, source, counts):
    data = (root / source['catalog']).read_text()
    if '<!DOCTYPE' in data.upper():
        raise ValueError('Invalid sitemap')
    base = source['base']
    published = {node.text.removeprefix(base) for node in ET.fromstring(data).findall('./{*}url/{*}loc')
                 if node.text and node.text.startswith(base)}
    counts['published'] = len(published)
    return published


def postgres(root, source, counts):
    published = sitemap(root, source, counts)
    for name, page in documents(root / source['archive'], source, lambda n: n.endswith('.html')):
        suffix = name.removeprefix('doc/src/sgml/html/')
        if suffix not in published:
            counts['unpublished'] += 1
            continue
        if suffix.startswith(('release-', 'legalnotice.', 'bookindex', 'ix0', 'index.')):
            counts['outside_scope'] += 1
            continue
        title = re.search(r'<title>(.*?)</title>', page)
        if not title or hidden(page):
            counts['hidden_or_invalid'] += 1
            continue
        yield name, suffix, html_text(title[1]), html_text(page.partition('<body')[2].partition('>')[2])


def ruby_40(text):
    if text.startswith('---\n'):
        meta, _, text = text[4:].partition('\n---\n')
        versions = dict(re.findall(r'(?m)^(since|until): "([\d.]+)"$', meta))
        if not versions.get('since', '') <= '4.0' < versions.get('until', '9'):
            return ''
    text = re.sub(r'(?ms)^ *(\x60{3,}|~{3,}).*?^ *\1 *$', '', text)
    active, output = [], []
    for line in text.splitlines():
        directive, _, version = line.partition(' ')
        if directive == '#%since':
            active.append(version <= '4.0')
        elif directive == '#%until':
            active.append(version > '4.0')
        elif directive == '#%version':
            lower, interval, upper = version.partition('...')
            active.append(lower <= '4.0' < (upper or '9') if interval else version == '4.0')
        elif directive == '#%else':
            active[-1] = not active[-1]
        elif directive == '#%end':
            active.pop()
        elif all(active) and not line.startswith(('#%', '{:')):
            output.append(line)
    if active:
        raise ValueError('Unclosed Ruby version directive')
    return '\n'.join(output)


def ruby_path(text):
    return re.sub(r'[^a-zA-Z0-9_]', lambda m: f'={ord(m[0]):02x}', text)


def ruby(root, source, counts):
    published = sitemap(root, source, counts)
    pattern = re.compile(r'manual/api/(?!test/)[\w/.-]+\.md')
    for name, raw in documents(root / source['archive'], source, pattern.fullmatch):
        sections = re.split(r'(?m)^(# (?:class|module|reopen) .+|## .+|### (?:module_function )?(?:def|const|gvar) .+)$',
                            ruby_40(raw))
        owner, entries = '', {}
        for heading, text in zip(sections[1::2], sections[2::2]):
            if heading.startswith('# '):
                owner = heading.split()[2] if not heading.startswith('# reopen') else ''
                suffix, title = 'class/' + ruby_path(owner) + '.html', owner
            elif heading.startswith(('## ', '### gvar ')) or not owner:
                continue
            else:
                match = re.match(r'### (def|module_function def|const) ([^(\s]+)', heading)
                if not match:
                    continue
                keyword, method = match.groups()
                kind = {'def': 'i', 'module_function def': 'm', 'const': 'c'}[keyword]
                if method.startswith((owner + '.', 'self.')):
                    method, kind = method.split('.', 1)[1], 's'
                suffix = f'method/{ruby_path(owner)}/{kind}/{ruby_path(method)}.html'
                title = owner + {'i': '#', 's': '.', 'm': '.', 'c': '::'}[kind] + method
            if not owner or suffix not in published:
                counts['unpublished_sections'] += 1
                continue
            body = prose(re.sub(r'\[(?:c|m|lib|ref|man|d|f):([^\]]+)\]', r'\1', text))
            if body:
                entries.setdefault((suffix, title), {})[body] = None
        for (suffix, title), parts in entries.items():
            yield name, suffix, title, ' '.join(parts)


def guides(root, source, counts):
    reader = source['reader']
    if reader == 'docker':
        published = sitemap(root, source, counts)
        pattern = r'content/(manuals|reference)/.+\.md'
    else:
        page = (root / source['catalog']).read_text()
        if hidden(page, follow_links=True):
            raise ValueError('Hidden contents page')
        published = set(re.findall(r'href="/((?:docs?|ref)/[^"?#]+)"', page))
        if reader == 'go':
            published = {path.removesuffix('.html') for path in published}
            pattern = r'_content/(doc|ref)/.+\.(md|html)'
        else:
            pattern = r'packages/documentation/copy/en/.+\.md'
        counts['published'] = len(published)
    for name, raw in documents(root / source['archive'], source, re.compile(pattern).fullmatch):
        if raw.startswith('<!--{') and reader == 'go':
            meta, _, body = raw[4:].partition('-->')
            fields = {k.lower(): v for k, v in json.loads(meta).items()}
        elif raw.startswith('---\n'):
            meta, _, body = raw[4:].partition('\n---\n')
            fields = {k: v.strip().strip('"\'') for k, v in re.findall(r'(?m)^(\w+): *(.*)$', meta)}
        else:
            counts['hidden_or_invalid'] += 1
            continue
        title = fields.get('title')
        if (not title or 'draft' in title.lower() or hidden(body)
                or fields.keys() & {'draft', 'hidden', 'noindex', 'redirect', 'archived', 'robots'}):
            counts['hidden_or_invalid'] += 1
            continue
        if reader == 'docker':
            path = name.removeprefix('content/').removeprefix('manuals/').removesuffix('.md')
            suffix = fields.get('url', path.removesuffix('/_index') + '/').lstrip('/')
            if (not suffix.startswith(tuple(source['scope'])) or 'release-notes' in suffix
                    or suffix.endswith('/feedback/') or suffix.startswith(
                        ('security/security-announcements/', 'security/authentication/2fa/'))):
                counts['outside_scope'] += 1
                continue
        elif reader == 'go':
            suffix = name.removeprefix('_content/').rsplit('.', 1)[0].removesuffix('/index')
            if suffix + '/' in published:
                suffix += '/'
        else:
            suffix = fields.get('permalink', '').lstrip('/')
        if suffix not in published:
            counts['unpublished'] += 1
            continue
        body = re.sub(r'(?s)\{\{.*?\}\}|\{#[^}]*\}', ' ', body)
        yield name, suffix, title, prose(body)


GIR_TYPES = {
    'alias': ('alias', 'alias'), 'bitfield': ('bitfield', 'flags'), 'callback': ('callback', 'callback'),
    'class': ('class', 'class'), 'constant': ('constant', 'const'), 'ctor': ('constructor', 'ctor'),
    'domain': ('enumeration', 'error'), 'enum': ('enumeration', 'enum'), 'function': ('function', 'func'),
    'interface': ('interface', 'iface'), 'method': ('method', 'method'), 'property': ('property', 'property'),
    'record': ('record', 'struct'), 'signal': ('signal', 'signal'), 'type_func': ('function', 'type_func'),
    'union': ('union', 'union'), 'vfunc': ('virtual-method', 'vfunc'),
}


def gir(root, source, counts):
    index = json.loads((root / source['catalog']).read_text())
    meta = index['meta']
    if meta['generator'] != 'gi-docgen' or source['member'] != f"{meta['ns']}-{meta['version']}.gir":
        raise ValueError('Wrong GIR publication index')
    counts['published'] = len(index['symbols'])
    for name, xml in documents(root / source['archive'], source, lambda n: n == source['member']):
        if '<!DOCTYPE' in xml.upper():
            raise ValueError('Invalid GIR')
        ns = ET.fromstring(xml).find('{*}namespace')
        if ns is None or ns.get('name') != meta['ns'] or ns.get('version') != meta['version']:
            raise ValueError('Wrong GIR namespace')
        nodes = {}
        for parent in [ns, *ns]:
            owner = '' if parent is ns else parent.get('name')
            for node in parent:
                if 'name' in node.attrib:
                    nodes[owner, node.tag.split('}')[-1], node.get('name')] = node
        for symbol in index['symbols']:
            kind = symbol['type']
            if kind not in GIR_TYPES or symbol.get('deprecated'):
                counts['outside_scope'] += 1
                continue
            tag, prefix = GIR_TYPES[kind]
            owner, member = symbol.get('type_name', ''), symbol['name']
            node = nodes.get((owner, tag, member))
            if (node is None or node.get('private') or node.get('deprecated')
                    or symbol.get('ident') != node.get('{http://www.gtk.org/introspection/c/1.0}identifier')):
                counts['unmatched_or_hidden'] += 1
                continue
            text = node.findtext('{*}doc')
            if not text or re.search(r'\b(?:TODO|FIXME)\b|only for internal use', text):
                counts['insufficient_prose'] += 1
                continue
            for arg in node.findall('{*}parameters/{*}parameter'):
                description = arg.findtext('{*}doc')
                if description:
                    text += '\n' + arg.get('name', '') + ' ' + description
            text += '\n' + node.findtext('{*}return-value/{*}doc', '')
            text = re.sub(r'(?s)\|\[.*?\]\|', ' ', text)
            text = re.sub(r'\[[a-z_]+@([^\]]+)\]', r'\1', text)
            text = re.sub(r'(?<!\w)(?:[@#](?=\w)|%(?=[A-Z]))', '', text)
            symbol_name = owner + '.' + member if owner else member
            yield name, f'{prefix}.{symbol_name}.html', meta['ns'] + '.' + symbol_name, prose(text)


def python_files(root, source, counts):
    package = source['package']
    prefix = len(package) - len(package.split('/')[-1])
    ignored = {'tests', 'test', 'testing', 'fixtures', 'benchmarks', 'extern', 'externals', '_vendor', 'vendor'}
    pattern = re.compile(re.escape(package) + r'/[\w/]+\.py')
    for path, text in documents(root / source['archive'], source, pattern.fullmatch):
        # The project notice alone does not cover all bundled modules.
        if (path.startswith(tuple(source.get('exclude_modules', []))) or ignored.intersection(path.split('/'))
                or Path(path).name.startswith('test_')):
            continue
        try:
            module = ast.parse(text)
        except SyntaxError:
            counts['unsupported_modules'] += 1
            continue
        name = path[prefix:-3].replace('/', '.').removesuffix('.__init__')
        yield path, name, module.body


def api_docs(root, source, counts):
    published = inventory(root / source['catalog'])
    counts['published'] = len(published)
    imports, definitions = {}, {}
    for path, module, statements in python_files(root, source, counts):
        for node in statements:
            if isinstance(node, ast.ImportFrom) and node.module and path.endswith('/__init__.py'):
                parts = module.split('.') if node.level else []
                if node.level > 1:
                    parts = parts[:1 - node.level]
                target = '.'.join([*parts, node.module])
                for exported in node.names:
                    imports[module + '.' + (exported.asname or exported.name)] = target + '.' + exported.name
            if not isinstance(node, (ast.FunctionDef, ast.ClassDef)) or node.name.startswith('_'):
                continue
            name = module + '.' + node.name
            definitions[name] = path, ast.get_docstring(node)
            if isinstance(node, ast.ClassDef):
                for method in node.body:
                    if isinstance(method, ast.FunctionDef) and not method.name.startswith('_'):
                        definitions[name + '.' + method.name] = path, ast.get_docstring(method)
    for stem, (suffix, _) in published.items():
        symbol = stem.split('/')[-1]
        if (not stem.startswith(tuple(source['scope'])) or suffix != stem + '.html'
                or not symbol.startswith(source['package'].split('/')[-1] + '.') or '._' in symbol):
            counts['outside_scope'] += 1
            continue
        parent, _, field = symbol.rpartition('.')
        key = imports.get(symbol, imports.get(parent, parent) + '.' + field)
        path, raw = definitions.get(key, (None, None))
        if not raw or re.search(r'(?im)^\s*\.\. (?:deprecated|raw|include)::|\b(?:TODO|FIXME)\b', raw):
            counts['unmatched_or_hidden'] += 1
            continue
        text = re.split(r'(?m)^(?:Examples?|References|See Also)\n-+|^\s*(?:>>>|\.\. (?:plot|code-block)::)'
                        r'|::\n\n +(?=import |from |def |class )', raw)[0]
        text = re.sub(r'(?m)^(-{3,}|\.\. .+)$|%\([^)]+\)s|:[\w:]+:(?=\x60)', '', text)
        yield path, suffix, symbol, prose(text)


READERS = {'sphinx': sphinx, 'postgres': postgres, 'ruby': ruby,
           'go': guides, 'typescript': guides, 'docker': guides, 'gir': gir, 'django': sphinx, 'python': api_docs}


def build(root, target, pins=None):
    if pins is None:
        pins = json.loads(PINS.read_text())
    policies = verify_inputs(root, pins['files'])
    target.mkdir(parents=True)
    totals = {}
    seen, unique = set(), {}
    with ((target / 'pages.jsonl').open('w') as pages, (target / 'manifest.jsonl').open('w') as manifest,
          (target / 'aliases.jsonl').open('w') as aliases, (target / 'urls.txt').open('w') as urls):
        for key, source in pins['sources'].items():
            counts = Counter()
            lang, base = source['lang'], source['base']
            notice = source['notice']
            (target / notice).write_bytes((root / notice).read_bytes())
            credit = {k: source[k] for k in ('revision', 'license', 'license_url', 'credit', 'notice')}
            changes = 'Plain text for search. Markup and code blocks removed.'
            if source['reader'] == 'gir':
                changes = '2026-12-21: Extracted public API descriptions, parameter and return text from GIR.'
            elif source['reader'] == 'python':
                changes = 'Extracted literal API docstrings as plain text. Examples and markup removed.'
            for name, suffix, title, body in READERS[source['reader']](root, source, counts):
                if (not suffix or suffix.startswith('/') or re.search(r'[?#%\\\s]', suffix)
                        or set(suffix.rstrip('/').split('/')) & {'', '.', '..'}):
                    counts['invalid_url'] += 1
                    continue
                url = base + suffix
                if not allowed(policies, url):
                    counts['blocked'] += 1
                    continue
                if not title or len(body) < 80 or (lang == 'ja' and not re.search('[ぁ-んァ-ン一-龠]', body)):
                    counts['insufficient_prose'] += 1
                    continue
                if url in seen:
                    raise ValueError(f'Duplicate URL {url}')
                seen.add(url)
                sha = hashlib.sha256(body.encode()).hexdigest()
                row = dict(url=url, title=title, lang=lang)
                if sha in unique:
                    counts['duplicate_body'] += 1
                    aliases.write(line(dict(row, source=key, path=name, duplicate_of=unique[sha])))
                    continue
                unique[sha] = url
                counts['accepted_' + lang] += 1
                pages.write(line(dict(row, body=body)))
                urls.write(url + '\n')
                manifest.write(line(dict(row, **credit, source=key, path=name, body_sha256=sha, changes=changes)))
            totals[key] = dict(counts)
    result = dict(sources=totals, urls=len(unique), pages_sha256=digest(target / 'pages.jsonl'),
                  manifest_sha256=digest(target / 'manifest.jsonl'), aliases_sha256=digest(target / 'aliases.jsonl'),
                  notices_sha256={s['notice']: pins['files'][s['notice']]['sha256']
                                   for s in pins['sources'].values()},
                  inputs_sha256={name: data['sha256'] for name, data in pins['files'].items()})
    (target / 'report.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archives', type=Path)
    parser.add_argument('out', type=Path)
    parser.add_argument('--supplement', action='store_true', help='Use the independent supplemental source set')
    args = parser.parse_args()
    pins = json.loads(PINS.read_text())
    print(json.dumps(build(args.archives, args.out, pins['supplement'] if args.supplement else pins), indent=2))
