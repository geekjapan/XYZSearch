"""Build a local corpus from pinned PHP DocBook archives and the published PHP search indexes."""
import argparse
from collections import Counter
import hashlib
import html
import json
from pathlib import Path
import re
from tempfile import TemporaryDirectory
import unicodedata
import xml.etree.ElementTree as ET

if __package__:
    from .archive_policy import MAX_BYTES, Robots
    from .manual_archives import digest, members
else:
    from archive_policy import MAX_BYTES, Robots
    from manual_archives import digest, members


REVISIONS = {
    'en': 'd083587714e593938a338ca1f4786a3f90716faf',
    'ja': 'aa9c6ec8dff7e8c5f67357fe457946cba92d09fb',
    'extensions': 'beb51130751338cc7b29f720408d4e2672a2fdb5',
}
INPUTS = {
    'en.tar.gz': '116a45f50b530af2d296423d2aa8f555dd4c3ad4f22c2f13dad94d0460963c3b',
    'ja.tar.gz': 'cdc14eb4db6826538abd967347a1f1ee7a8d7db0de14b7910ad8f8d948f0bad0',
    'extensions.tar.gz': 'c6b7852e5f4b5a9b1307e990e1a9994b5802b50cc3ab66dd280ea059602aebcd',
    'en.json': '50398eab1f73b77b30b5fefc32c1af0c86be56f3821aebe7659e3a2a83e02705',
    'ja.json': 'f9f4678a59f29ccb4bda1425cf7082a3a9aa97643b1af259df430cce05f5fd51',
    'www.php.net.robots': 'f94f2698fb4ea74efc64b0b61afff9a2fb05982f38fe6fbd0e4521cf668cd2e4',
    'codeload.github.com.robots.404': 'd5558cd419c8d46bdc958064cb97f963d1ea793866414c025906ec15033512ed',
}
XML_ID = '{http://www.w3.org/XML/1998/namespace}id'
SCOPE = (r'(?:(?:reference|language|install|features|security)/[A-Za-z0-9_./-]+'
         r'|appendices/(?:comparisons|configure/index|debugger|filters|ini\.core|ini\.sections|reserved|'
         r'tokens|transports|userlandnaming)|faq/(?:build|com|databases|html|installation|passwords|using))\.xml')
UNSUPPORTED = re.compile(
    r'<!DOCTYPE|<!ENTITY|\b(?:noindex|nosnippet|nofollow)\b|status=["\']draft["\']|'
    r'&[\w.-]*(?:undocumented|deprecated|removed|experimental|unmaintained|alias|\.arg\.)[\w.-]*;', re.I)
NON_PROSE = re.compile(r'\ufffd|<\?|<!--|-->|</?[a-zA-Z][^>]*>|\b(?:TODO|FIXME)\b|[:：,]$|'
                       r'[\w.%+-]+@[\w.-]+\.[A-Za-z]{2,}')
JAPANESE = re.compile('[ぁ-んァ-ン一-龯]')
LITERALS = set('true false null array string object float integer bool boolean int void mixed '
               'scalar numeric resource callable iterable never php.ini foreach finally catch yield throw'.split())
INLINE = set('literal function parameter constant link classname type methodname exceptionname acronym '
             'emphasis varname filename code option command interfacename property envar enumname userinput '
             'productname quote replaceable abbrev modifier systemitem tag package'.split())
SKIP = set('example informalexample screen programlisting methodsynopsis classsynopsis title literallayout '
           'simplelist synopsis script style table informaltable'.split())


def read_pinned(root, name, limit):
    with (root / name).open('rb') as stream:
        data = stream.read(limit + 1)
    if len(data) > limit or hashlib.sha256(data).hexdigest() != INPUTS[name]:
        raise ValueError(f'{name}: metadata size or checksum mismatch')
    return data.decode('utf-8')


def published(root, edition, lang, rules, counts):
    if not rules.allowed(f'https://www.php.net/js/search-index.php?lang={lang}'):
        raise ValueError('unverified or restricted PHP publication index')
    names = {}
    for item in json.loads(read_pinned(root, f'{lang}.json', 8 << 20)):
        if item.get('manual', lang) != edition:
            continue
        slug = item['id']
        title = ' '.join(html.unescape(item['name']).split())
        if not re.fullmatch(r'[A-Za-z0-9]+(?:[_.-][A-Za-z0-9]+)*', slug) or not title:
            counts['invalid_index_entry'] += 1
        elif slug in names:
            counts['alias'] += 1
            names[slug].append(title)
        else:
            names[slug] = [title]
    counts['published'] = len(names)
    return names


def entity(match):
    name = match[1]
    if name in ('amp', 'lt', 'gt', 'quot', 'apos'):
        return match[0]
    return name if name in LITERALS else '\ufffd'


def inline_text(node):
    for item in node.iter():
        if item is not node and (item.tag not in INLINE or (len(item) == 0 and not item.text)):
            return ''
    text = ' '.join(''.join(node.itertext()).split())
    return '' if NON_PROSE.search(text) else text


def paragraphs(node, names, label=''):
    if node.tag in SKIP or node.get('role') in ('examples', 'seealso', 'comment', 'changelog'):
        return
    if node.tag == 'varlistentry':
        term = node.find('term')
        value = inline_text(term) if term is not None else ''
        label = f'[{value}] ' if value and len(value) <= 80 else ''
    if node.tag in ('para', 'simpara', 'refpurpose'):
        text = inline_text(node)
        if text:
            yield text, label, node.tag
            return
    for child in node:
        if child.get(XML_ID) not in names:
            yield from paragraphs(child, names, label)


def excerpt(node, names):
    lines = {}
    for text, label, tag in paragraphs(node, names):
        key = unicodedata.normalize('NFKC', text).casefold().rstrip('. 。')
        if key:
            lines[key] = (text, label, tag)
    for key, (_, _, tag) in list(lines.items()):
        if tag == 'refpurpose' and any(key in other for other in lines if other != key):
            del lines[key]
    if not any(tag != 'refpurpose' and len(text) >= 30 for text, _, tag in lines.values()):
        return ''
    prose = ' '.join(text for text, _, _ in lines.values()
                     if JAPANESE.search(text) or (' ' in text and len(re.findall('[A-Za-z]{2,}', text)) >= 3))
    if len(prose) < 80:
        return ''
    return '\n'.join(label + text for text, label, _ in lines.values())


def documents(root, edition, rules, counts):
    lang = 'ja' if edition == 'ja' else 'en'
    names = published(root, edition, lang, rules, counts)
    base = f'https://www.php.net/manual/{edition}/'
    archive = f'{edition}.tar.gz'
    prefix = f'doc-{edition}-{REVISIONS[edition]}'
    found = {}
    for path, text in members(root / archive, prefix, INPUTS[archive], SCOPE):
        if UNSUPPORTED.search(text) or (lang == 'ja' and 'Status: ready' not in text):
            counts['skipped_xml'] += 1
            continue
        xml = ET.fromstring(re.sub(r'&([A-Za-z][A-Za-z0-9._-]*);', entity, text))
        for node in xml.iter():
            node.tag = node.tag.removeprefix('{http://docbook.org/ns/docbook}')
        for node in xml.iter():
            slug = node.get(XML_ID)
            if slug not in names:
                continue
            if slug in found:
                found[slug] = None
                continue
            url = base + slug + '.php'
            primary = node.findtext('refnamediv/refname')
            title = primary if primary in names[slug] else names[slug][0]
            found[slug] = (url, title, path, excerpt(node, names) if rules.allowed(url) else None)
    counts['missing_source'] = len(names) - len(found)
    for slug, match in found.items():
        if match is None:
            counts['ambiguous_source'] += 1
            continue
        url, title, path, body = match
        if body is None:
            counts['policy_denied'] += 1
        elif not body or body.startswith(('Alias of ', '別名 ')):
            counts['insufficient_prose'] += 1
        elif lang == 'ja' and len(JAPANESE.findall(body)) < max(12, len(body) / 8):
            counts['language_mismatch'] += 1
        else:
            yield dict(url=url, title=title, body=body, lang=lang), path


def build(root, output):
    if output.exists():
        raise FileExistsError('choose a new PHP output directory')
    if read_pinned(root, 'codeload.github.com.robots.404', MAX_BYTES) != '404: Not Found':
        raise ValueError('expected the recorded codeload policy response')
    rules = Robots(read_pinned(root, 'www.php.net.robots', MAX_BYTES))
    counts = {edition: Counter() for edition in REVISIONS}
    seen = set()
    with TemporaryDirectory(dir=output.parent) as tmp:
        folder = Path(tmp)
        with (folder / 'pages.jsonl').open('w', encoding='utf-8') as pages, \
                (folder / 'manifest.jsonl').open('w', encoding='utf-8') as manifest:
            for edition, revision in REVISIONS.items():
                for row, path in documents(root, edition, rules, counts[edition]):
                    prose = re.sub(r'(?m)^\[.{1,80}?\] ', '', row['body'])
                    text = unicodedata.normalize('NFKC', prose).casefold()
                    key = hashlib.sha256(' '.join(text.split()).encode()).digest()
                    if key in seen:
                        counts[edition]['duplicate_body'] += 1
                        continue
                    seen.add(key)
                    entry = dict(
                        url=row['url'], title=row['title'], lang=row['lang'], path=path,
                        source=f'php/doc-{edition}', revision=revision,
                        body_sha256=hashlib.sha256(row['body'].encode()).hexdigest(),
                        credit='Copyright © 1997-2026 PHP Documentation Group',
                        license='CC-BY-3.0', license_url='https://creativecommons.org/licenses/by/3.0/',
                        copyright_url=f'https://www.php.net/manual/{edition}/copyright.php',
                        changes='XYZSearch plain-text excerpts. Removed DocBook markup and examples.',
                    )
                    pages.write(json.dumps(row, ensure_ascii=False, sort_keys=True) + '\n')
                    manifest.write(json.dumps(entry, ensure_ascii=False, sort_keys=True) + '\n')
                    counts[edition]['accepted_' + row['lang']] += 1
        report = dict(urls=len(seen), sources=counts, inputs_sha256=INPUTS, notices_sha256={},
                      pages_sha256=digest(folder / 'pages.jsonl'),
                      manifest_sha256=digest(folder / 'manifest.jsonl'))
        (folder / 'report.json').write_text(json.dumps(report, indent=2, sort_keys=True) + '\n')
        folder.rename(output)
    return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('inputs', type=Path)
    parser.add_argument('out', type=Path)
    args = parser.parse_args()
    print(json.dumps(build(args.inputs, args.out), indent=2, sort_keys=True))
