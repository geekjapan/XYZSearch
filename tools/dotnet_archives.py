"""Build English .NET API pages offline from pinned XML and publication lists."""
import argparse
from collections import Counter, defaultdict
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import re
import tarfile
from tempfile import TemporaryDirectory
from unicodedata import normalize
import xml.etree.ElementTree as ET

if __package__:
    from .archive_policy import MAX_BYTES, Robots
else:
    from archive_policy import MAX_BYTES, Robots


PINS = Path(__file__).resolve().parents[1] / 'docs/dotnet-sources.json'
BASE = 'https://learn.microsoft.com/en-us/dotnet/api/'
INDEX = 'https://learn.microsoft.com/_sitemaps/sitemapindex.xml'
NS = '{http://www.sitemaps.org/schemas/sitemap/0.9}'
VIEWS = {'net-11.0': '.NET 11', 'windowsdesktop-11.0': '.NET 11 Windows Desktop',
         'net-11.0-pp': '.NET 11 Packages'}


def checked(path, pins, limit):
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    if len(data) > limit or sha256(data).hexdigest() != pins['sha256'][path.name]:
        raise ValueError(f'{path.name} size or checksum mismatch')
    return data


class RejectDoctype(ET.TreeBuilder):
    def doctype(self, name, pubid, system):
        raise ValueError('unexpected document type')


def parse_xml(data):
    return ET.fromstring(data, parser=ET.XMLParser(target=RejectDoctype()))


def published(root, policy, pins):
    rules = Robots(checked(policy / 'learn.microsoft.com.robots', pins, MAX_BYTES).decode())
    if not rules.allowed(INDEX):
        raise ValueError('sitemap index disallowed or unverified')
    index = parse_xml(checked(policy / 'ms-index', pins, 1 << 20))
    listed = {e.text for e in index.findall(f'{NS}sitemap/{NS}loc')}
    pages = {}
    seen = set()
    for name, sitemap in pins['sitemaps'].items():
        if sitemap not in listed or not rules.allowed(sitemap):
            raise ValueError(f'{name} not published or disallowed')
        tree = parse_xml(checked(root / name, pins, 50 << 20))
        for node in tree.findall(f'{NS}url/{NS}loc'):
            url = node.text or ''
            path, _, view = url.partition('?view=')
            if not path.startswith(BASE):
                continue
            slug = path[len(BASE):]
            if slug in seen:
                pages.pop(slug, None)
                continue
            seen.add(slug)
            if view in pins['views'] and rules.allowed(url):
                pages[slug] = (url, view, name)
    return pages


def mention(reference):
    topic = reference.partition('?')[0].partition('(')[0].removesuffix('.#ctor')
    name = topic.split('.')[-1].partition('`')[0].rstrip('*')
    return f'\x01{name}\x02' if re.fullmatch(r'[A-Za-z_]\w*', name) else '<unsupported>'


def inline_text(field):
    text = field.text or ''
    for tag in field:
        if tag.tag == 'see':
            text += mention(tag.get('cref') or tag.get('langword') or '')
        elif tag.tag in ('paramref', 'typeparamref'):
            text += mention(tag.get('name', ''))
        elif tag.tag == 'format' and tag.get('type') == 'text/markdown' and not len(tag):
            text += tag.text or ''
        elif tag.tag == 'para':
            text += '\n\n' + inline_text(tag) + '\n\n'
        else:
            return '<unsupported>'
        text += tag.tail or ''
    return text


NON_PROSE = re.compile(
    r'(?m)^\s*(?:#|[-+] |::|~~~)|[<>{}\[\]|`*#=\\]|://|::|'
    r'\b(?!O\()[A-Za-z_]\w*\((?!s\))')
OMITTED = re.compile(
    r'\b(?:for more information|following (?:code|snippet|table|list|sample)|'
    r'(?:previous|preceding|following|this|the|that) (?:code )?example|example (?:shows|demonstrates|illustrates))\b',
    re.I)


def paragraphs(field):
    text = re.sub(r'<xref:([^<>]+)>', lambda m: mention(m[1]), inline_text(field))
    text = re.sub(r'`([A-Za-z_]\w*)`', lambda m: mention(m[1]), text)
    text = re.sub(r'(?<!!)\[([^\[\]\n]+)\]\([^()\s]+\)', r'\1', text)
    text = re.sub(r'(?<=\w)\x01', ' \x01', text)
    text = re.sub(r'\x02(?=[\w\x01])(?!s\b)', '\x02 ', text)
    for part in re.split(r'\n\s*\n', text):
        part = re.sub(r'^\s*## Remarks\s*\n?', '', part).strip()
        if not part:
            continue
        if NON_PROSE.search(part) or not part.endswith(('.', '!', '?', '.)')):
            break
        for sentence in re.split(r'(?<=[.!?])\s+(?=[A-Z])', part):
            if OMITTED.search(sentence):
                return
            if sentence != 'To be added.':
                yield ' '.join(sentence.split())


BOILERPLATE = re.compile(
    r'\b(?:when overridden in a derived class|gets(?: or sets)?|sets|returns|indicates|'
    r'a value (?:that (?:specifies|represents|indicates|determines)|indicating) whether|'
    r'initializes a new instance of the|this class cannot be inherited|the default(?: value)? is|'
    r'true|false|otherwise|null)\b|\x01[^\x02]*\x02', re.I)


def prose(node):
    docs = node.find('Docs')
    if (docs is None or docs.find('forInternalUseOnly') is not None
            or docs.find('inheritdoc') is not None):
        return '', ()
    lines = [line for field in docs.findall('summary') for line in paragraphs(field)]
    if not lines:
        return '', ()
    for key in ('value', 'returns', 'remarks'):
        for field in docs.findall(key):
            lines.extend(paragraphs(field))
    text = ' '.join(dict.fromkeys(lines))
    for param in docs.findall('typeparam') + docs.findall('param'):
        name = param.get('name', '')
        description = ' '.join(paragraphs(param))
        if description and re.fullmatch(r'[a-zA-Z_]\w*', name):
            text += f'\n\n\x01{name}\x02\n{description}'
    if re.search(r'not intended|for internal use only|\bwww\.|@|'
                 r'following (?:code )?example|\bto be added\b|for more information', text, re.I):
        return '', ()
    words = tuple(word.lower() for word in re.findall(r'\b[A-Za-z][a-z]+\b', BOILERPLATE.sub(' ', text)))
    return text.replace('\x01', '').replace('\x02', ''), words


def hidden(node, rules):
    for rule in rules:
        if rule.get('expose') == 'false':
            return True
        for block in rule.findall('attributeFilter[@expose="false"]'):
            if any(block.attrib['name'] in (attr.text or '')
                   for attr in node.findall('Attributes/Attribute/AttributeName')):
                return True
    return False


def visible_nodes(api, filters, namespace, type_name):
    rules = [rule for rule in filters.get(namespace, ())
             if rule.get('name') in ('*', type_name)]
    if hidden(api, rules):
        return
    yield api
    member_rules = [m for rule in rules for m in rule.findall('memberFilter')]
    for node in api.findall('Members/Member'):
        matches = (r for r in member_rules if r.get('name') in ('*', node.get('MemberName')))
        if not hidden(node, matches):
            yield node


def topics(api, path, ids, published_pages, filters):
    signature = api.find('TypeSignature[@Language="DocId"]')
    if signature is None:
        return
    type_id = signature.get('Value')
    _, namespace, filename = path.split('/')
    stem = filename.removesuffix('.xml').replace('+', '.')
    if type_id != 'T:' + namespace + '.' + stem:
        return
    type_name = api.attrib['FullName'].replace('+', '.')
    groups = {}
    for node in visible_nodes(api, filters, namespace, stem):
        sig = node.find(node.tag + 'Signature[@Language="DocId"]')
        if sig is None:
            continue
        doc_id = sig.attrib['Value']
        name = doc_id[2:].partition('(')[0].partition('``')[0]
        title = type_name
        if node is not api:
            member = node.attrib['MemberName'].partition('<')[0]
            if member == '.ctor':
                title += ' constructor'
                member = '#ctor'
            elif re.fullmatch(r'[A-Za-z_]\w*', member):
                title += '.' + member
            else:
                continue
            if name != type_id[2:] + '.' + member:
                continue
        slug = name.lower().replace('`', '-').replace('#ctor', '-ctor')
        if slug not in published_pages:
            continue
        url, view, sitemap = published_pages[slug]
        if type_id not in ids[view] or (doc_id != type_id and doc_id not in ids[view][type_id]):
            continue
        if 'FrameworkAlternate' in sig.attrib and view not in sig.get('FrameworkAlternate').split(';'):
            continue
        body, words = prose(node)
        page = dict(url=url, title=f'{title} ({VIEWS[view]})', lang='en', body=body)
        source = dict(path=path, doc_id=doc_id, sitemap=sitemap, view=view,
                      prose_letters=sum(map(len, set(words))))
        groups.setdefault(slug, []).append((page, source, words))
    for group in groups.values():
        if len({(page['title'], source['doc_id'][0]) for page, source, _ in group}) == 1:
            yield max(group, key=lambda record: record[1]['prose_letters'])


def documents(root, policy, pins, target, published_pages):
    if checked(policy / 'codeload.github.com.404', pins, MAX_BYTES) != b'404: Not Found':
        raise ValueError('unverified archive host policy')
    data = checked(root / 'dotnet-api-docs.tgz', pins, 160 << 20)
    with tarfile.open(fileobj=BytesIO(data), mode='r:gz') as archive:
        if archive.pax_headers.get('comment') != pins['revision']:
            raise ValueError('archive revision mismatch')
        files = {}
        total = 0
        for number, item in enumerate(archive):
            total += item.size
            if number >= 100_000 or total > 1 << 30 or item.size > 12 << 20:
                raise ValueError('oversized archive')
            top, _, path = item.name.partition('/')
            if top != 'dotnet-api-docs-main' or '..' in path.split('/') or path.startswith('/'):
                raise ValueError('invalid archive path')
            if item.isdir():
                continue
            if not item.isfile() or not path or path in files:
                raise ValueError('duplicate or invalid archive member')
            files[path] = item
        for name, expected in pins['notices'].items():
            notice = archive.extractfile(files[name]).read()
            if sha256(notice).hexdigest() != expected:
                raise ValueError(f'{name} mismatch')
            (target / name).write_bytes(notice)

        ids = {}
        for view in pins['views']:
            index = parse_xml(archive.extractfile(files[f'xml/FrameworksIndex/{view}.xml']).read())
            if index.get('Name') != view:
                raise ValueError('framework index mismatch')
            ids[view] = {n.attrib['Id']: {m.attrib['Id'] for m in n.findall('Member')}
                         for n in index.findall('Namespace/Type')}

        rules = parse_xml(archive.extractfile(files['xml/_filter.xml']).read())
        filters = {n.attrib['name']: n.findall('typeFilter')
                   for n in rules.findall('apiFilter[@apply="true"]/namespaceFilter')}
        for path, item in files.items():
            if not re.fullmatch(r'xml/(?!FrameworksIndex/)[\w.]+/[\w+`]+\.xml', path):
                continue
            api = parse_xml(archive.extractfile(item).read())
            yield from topics(api, path, ids, published_pages, filters)


def phrases(words):
    return zip(*(words[i:] for i in range(7)))


def eligible(records, counts):
    candidates = []
    seen = set()
    frequency = Counter()
    for page, source, words in records:
        if page['url'] in seen:
            raise ValueError('ambiguous URL across XML files')
        seen.add(page['url'])
        if source['prose_letters'] < 80:
            counts['insufficient_prose'] += 1
            continue
        candidates.append((page, source, words))
        frequency.update(set(phrases(words)))
    for page, source, words in candidates:
        repeated = set()
        for start, phrase in enumerate(phrases(words)):
            if frequency[phrase] >= 6:
                repeated.update(range(start, start + 7))
        distinct = {word for i, word in enumerate(words) if i not in repeated}
        source['prose_letters'] = sum(map(len, distinct))
        if source['prose_letters'] < 80:
            counts['frequent_phrases'] += 1
            continue
        yield page, source, frozenset(words)


def unique(records, counts):
    """Retain one body per normalized text and per five-sixths Jaccard match."""
    rows = list(eligible(records, counts))
    frequency = Counter(word for _, _, words in rows for word in words)
    prefixes = defaultdict(set)
    bodies = set()
    for page, source, words in rows:
        key = ' '.join(normalize('NFKC', page['body']).casefold().split())
        ordered = sorted(words, key=lambda word: (frequency[word], word))
        prefix = ordered[:len(words) // 6 + 1]
        if key in bodies or any(11 * len(prior & words) >= 5 * (len(prior) + len(words))
                                for word in prefix for prior in prefixes[word]):
            counts['duplicate_or_template'] += 1
            continue
        bodies.add(key)
        for word in prefix:
            prefixes[word].add(words)
        yield page, source


def build(root, policy, out):
    if out.exists():
        raise FileExistsError('choose a new output directory')
    pins = json.loads(PINS.read_text())
    urls = published(root, policy, pins)
    counts = Counter()
    views = Counter()
    with TemporaryDirectory(dir=out.parent) as tmp:
        target = Path(tmp)
        with ((target / 'pages.jsonl').open('w', encoding='utf-8') as pages,
              (target / 'manifest.jsonl').open('w', encoding='utf-8') as manifest):
            records = documents(root, policy, pins, target, urls)
            for page, source in unique(records, counts):
                entry = dict(url=page['url'], title=page['title'], lang='en', **source,
                             source='https://github.com/dotnet/dotnet-api-docs', revision=pins['revision'],
                             credit='Microsoft and contributors', license='CC-BY-4.0',
                             license_url='https://creativecommons.org/licenses/by/4.0/',
                             changes='Selected one declaration per URL and converted XML documentation to plain text.',
                             body_sha256=sha256(page['body'].encode()).hexdigest())
                pages.write(json.dumps(page, sort_keys=True, ensure_ascii=False) + '\n')
                manifest.write(json.dumps(entry, sort_keys=True, ensure_ascii=False) + '\n')
                counts['accepted'] += 1
                views[source['view']] += 1
        report = dict(counts, views=views, published=len(urls), unmatched=len(urls) - counts.total(),
                      inputs=pins['sha256'], notices_sha256=pins['notices'], revision=pins['revision'])
        for name in ('pages', 'manifest'):
            report[name + '_sha256'] = sha256((target / (name + '.jsonl')).read_bytes()).hexdigest()
        (target / 'report.json').write_text(json.dumps(report, indent=2, sort_keys=True) + '\n')
        target.rename(out)
    return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archives', type=Path)
    parser.add_argument('publication', type=Path)
    parser.add_argument('out', type=Path)
    args = parser.parse_args()
    print(json.dumps(build(args.archives, args.publication, args.out), indent=2, sort_keys=True))
