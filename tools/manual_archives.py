"""Prepare rustxng-index input from local, pinned Rust and MDN source snapshots.

No network access, unpacking, JS, template execution or fetching links. The
publisher's current URL list is an additional allowlist, never a seed list.
"""
import argparse
from collections import Counter
import gzip
import hashlib
import html
from html.parser import HTMLParser
import json
from pathlib import Path
import re
import tarfile
import xml.etree.ElementTree as ET

if __package__:
    from .archive_policy import MAX_BYTES, Robots
else:
    from archive_policy import MAX_BYTES, Robots


PINS = Path(__file__).resolve().parents[1] / 'docs/manual-sources.json'
BOOK = {'en': 'https://doc.rust-lang.org/book/', 'ja': 'https://doc.rust-jp.rs/book-ja/'}
MDN = {'en': 'https://developer.mozilla.org/en-US/docs/', 'ja': 'https://developer.mozilla.org/ja/docs/'}
LANGS = {'en': 'en-US', 'ja': 'ja'}
PRODUCT = 'XYZSearch'
INDEX_RESTRICTION = re.compile(r'\b(?:noindex|none|nosnippet|max-snippet|noarchive|no-store)\b', re.I)


def robots_content(attrs):
    name = (attrs.get('name') or '').strip().lower()
    return (attrs.get('content') or '') if name in ('robots', PRODUCT.lower()) else ''


def restricted_meta(attrs):
    return ((attrs.get('http-equiv') or '').strip().lower() == 'refresh'
            or INDEX_RESTRICTION.search(robots_content(attrs)) is not None)


class PagePolicy(HTMLParser):
    def __init__(self, page):
        super().__init__()
        self.restricted = False
        self.nofollow = False
        self.feed(page)
        self.close()

    def handle_starttag(self, tag, attrs):
        fields = dict(attrs)
        if 'data-nosnippet' in fields:
            self.restricted = True
        if tag == 'meta':
            if restricted_meta(fields):
                self.restricted = True
            if re.search(r'\b(nofollow|none)\b', robots_content(fields), re.I):
                self.nofollow = True


def hidden(page, *, follow_links=False):
    policy = PagePolicy(page)
    return policy.restricted or (follow_links and policy.nofollow)


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def members(path, root, checksum, pattern):
    """Read regular files in place. Verify source identity before decompression."""
    if path.stat().st_size > 128 << 20 or digest(path) != checksum:
        raise ValueError(f'{path.name}: archive size or checksum mismatch')
    seen = set()
    total = 0
    with tarfile.open(path, 'r|gz') as archive:
        for number, entry in enumerate(archive):
            total += entry.size
            if number >= 250000 or total > 1 << 30:
                raise ValueError('oversized archive')
            prefix, _, name = entry.name.partition('/')
            if prefix != root or name.startswith('/') or '..' in name.split('/'):
                raise ValueError('invalid archive path')
            if not entry.isfile() or not re.fullmatch(pattern, name):
                continue
            if name in seen or entry.size > 1 << 20:
                raise ValueError('duplicate or oversized document')
            seen.add(name)
            yield name, archive.extractfile(entry).read().decode('utf-8')


def prose(text):
    """Project Markdown into plain text without code blocks or translator notes."""
    text = re.sub(r'(?s)<!--.*?-->', ' ', text)
    text = re.sub(r'(?is)<(pre|script|style|iframe)\b[^>]*>.*?</\1>', ' ', text)
    lines = []
    fence = None
    for line in text.splitlines():
        line = line.strip()
        if fence:
            if line.startswith(fence) and not line.strip(fence[0]):
                fence = None
            continue
        marker = re.match(r'(\x60{3,}|~{3,})', line)
        if marker:
            fence = marker[1]
        elif not re.match(r'\[[^]]+\]:', line):
            lines.append(line.lstrip('#> '))
    text = ' '.join(lines)
    if re.search(r'(?i)<meta\b|data-nosnippet', text) and hidden(re.sub(r'`[^`]*`', '', text)):
        return ''
    text = re.sub(r'\{\{[^{}]*\}\}|</?[A-Za-z][^>]*>', ' ', text)
    text = re.sub(r'!?\[([^][]+)\](?:\([^)]*\)|\[[^]]*\])', r'\1', text)
    text = re.sub(r'\x60+|\*{1,2}', '', text)
    return ' '.join(html.unescape(text).split())


def mdn_page(text, lang, published):
    if not text.startswith('---\n'):
        return None
    meta, end, body = text[4:].partition('\n---\n')
    if not end or re.search(r'(?mi)^(?:draft|noindex|redirect|archived):', meta):
        return None
    # Only support simple single-line heading and slug fields.
    fields = dict(re.findall(r'(?m)^(title|slug): +(.+)$', meta))
    title = fields.get('title', '').strip().strip('"\'')
    slug = fields.get('slug', '')
    url = MDN[lang] + slug
    if (not title or url not in published or not slug.startswith('Web/')
            or re.search(r'[?#%\\\s]', slug) or set(slug.split('/')) & {'', '.', '..'}):
        return None
    row = dict(url=url, lang=lang, title=title, body=prose(body))
    if lang == 'ja':
        row['translation_of'] = MDN['en'] + slug
        source = re.search(r'(?m)^ +sourceCommit: +([a-f0-9]{40})$', meta)
        row['source_commit'] = source[1] if source else None
    return row


def book_pages(files, lang, published, counts):
    summary = re.sub(r'(?s)<!--.*?-->', '', files['src/SUMMARY.md'])
    chapters = {}
    for title, stem in re.findall(r'\[([^]]+)\]\(([a-z0-9-]+)\.md\)', summary):
        if stem != 'title-page':
            chapters[stem] = prose(title)
    original = len(chapters)
    chapters = {stem: title for stem, title in chapters.items()
                if stem + '.html' in published and f'src/{stem}.md' in files}
    counts['not_published_or_invalid'] += original - len(chapters)
    if 'title-page.html' not in published or not chapters:
        raise ValueError('book table of contents missing')
    for stem in ['title-page', *chapters]:
        name = f'src/{stem}.md'
        raw = re.sub(r'(?s)<!--.*?-->', '', files[name])
        heading = re.search(r'(?m)^# (.+)$', raw)
        title = prose(heading[1]) if heading else chapters[stem]
        body = prose(raw)
        suffix = stem + '.html' if stem != 'title-page' else ''
        if not suffix:
            body += ' ' + ' '.join(chapters.values())
        row = dict(url=BOOK[lang] + suffix, lang=lang, title=title, body=body, path=name)
        if lang == 'ja':
            row['translation_of'] = BOOK['en'] + suffix
        yield row


def publication_rules(path):
    with path.open('rb') as stream:
        body = stream.read(MAX_BYTES + 1)
    # docs/manuals.md records a verified HTTP 404 as an empty file for this host only.
    if not body and path.name == 'rust-lang.org.robots':
        return Robots('User-agent: *\nDisallow:')
    return Robots(body.decode('utf-8'))


def published_mdn(root, lang):
    tag = LANGS[lang].lower()
    with gzip.open(root / f'{tag}.sitemap.xml.gz') as stream:
        data = stream.read((8 << 20) + 1)
    if len(data) > 8 << 20 or b'<!DOCTYPE' in data.upper():
        raise ValueError('invalid sitemap')
    rules = publication_rules(root / 'developer.mozilla.org.robots')
    return {node.text for node in ET.fromstring(data).findall('./{*}url/{*}loc')
            if node.text and node.text.startswith(MDN[lang] + 'Web/')
            and rules.allowed(node.text)}


def website(files, lang, root):
    """Use technical pages linked directly from each locale's published home."""
    base = '/' if lang == 'en' else '/ja/'
    source = (root / f'rust-{lang}.html').read_text()
    title = re.search(r'(?is)<title>\s*([^<]+)</title>', source)
    if not title or hidden(source, follow_links=True):
        raise ValueError('unconfirmed Rust homepage')
    directory = f'locales/{LANGS[lang]}/'
    common = files[directory + 'common.ftl']
    start = re.search(r'(?m)^getting-started = (.+)$', common)[1]
    links = set(re.findall(r'href="(/[^"]*)"', source))
    rules = publication_rules(root / 'rust-lang.org.robots')
    for suffix in ('', 'learn', 'learn/get-started', 'tools', 'tools/install',
                   'what/cli', 'what/embedded', 'what/wasm', 'what/networking'):
        url = 'https://rust-lang.org' + base + suffix
        if suffix and base + suffix not in links:
            continue
        if not rules.allowed(url):
            continue
        section = suffix.split('/')[0]
        name = directory + (suffix.split('/')[-1] if section == 'what' else section or 'homepage') + '.ftl'
        ftl = files[name]
        if section in ('learn', 'tools'):
            template = suffix if '/' in suffix else suffix + '/index'
            ftl = ftl.split(f'## {template}.hbs\n', 1)[1].split('\n## ', 1)[0]
        ftl = ftl.replace('{ getting-started }', start)
        fields = re.findall(r'(?m)^([\w-]+) =([^\n]*(?:\n[ \t]+[^\n]*)*)', ftl)
        values = [value.strip() for key, value in fields
                  if not key.endswith('-alt') and not value.strip().startswith('https://')]
        heading = title[1].strip()
        if suffix:
            page_title = next((value.strip() for key, value in fields if key.endswith('-page-title')), None)
            if not page_title:
                raise ValueError('missing localized page title')
            heading = page_title + ' - ' + heading
        body = prose(re.sub(r'\{[^}]+\}', '', ' '.join(values)))
        row = dict(url=url, title=heading, body=body, lang=lang, path=name)
        if lang == 'ja':
            row['translation_of'] = 'https://rust-lang.org/' + suffix
        yield row


def pages(root, target, key, pin, published, counts):
    prefix = pin['repo'].split('/')[1] + '-' + pin['sha']
    path = root / f'{key}.tar.gz'
    lang = 'ja' if key.endswith('_ja') else 'en'
    mdn = key.startswith('mdn')
    license_name = 'LICENSE.md' if mdn else 'LICENSE-MIT'
    if mdn:
        pattern = 'files/' + LANGS[lang].lower() + r'/web/.+/index\.md'
    elif key == 'rust_site':
        pattern = r'locales/(en-US|ja)/(homepage|common|learn|tools|cli|embedded|wasm|networking)\.ftl'
    else:
        pattern = r'src/[\w-]+\.md'
    files = {}
    for name, contents in members(path, prefix, pin['archive_sha256'], re.escape(license_name) + '|' + pattern):
        if name == license_name:
            (target / f'{key}-{name}').write_text(contents)
        elif mdn:
            row = mdn_page(contents, lang, published[lang])
            if row is None:
                counts['not_published_or_invalid'] += 1
                continue
            slug = row['url'].removeprefix(MDN[lang])
            if not all(MDN[other] + slug in published[other] for other in LANGS):
                counts['unpaired_locale'] += 1
                continue
            row['path'] = name
            yield row
        else:
            files[name] = contents
    if not (target / f'{key}-{license_name}').is_file():
        raise ValueError('license missing')
    if key == 'rust_site':
        for locale in LANGS:
            yield from website(files, locale, root)
    elif not mdn:
        toc = (root / f'toc-{lang}.html').read_text()
        host = BOOK[lang].split('/')[2]
        rules = publication_rules(root / f'{host}.robots')
        if PagePolicy(toc).nofollow:
            raise ValueError('book contents page forbids following links')
        if not rules.allowed(BOOK[lang]):
            raise ValueError('book root disallowed or robots.txt unverified')
        entries = {entry for entry in re.findall(r'href="([a-z0-9-]+\.html)"', toc)
                   if rules.allowed(BOOK[lang] + entry)}
        yield from book_pages(files, lang, entries, counts)


def line(record):
    return json.dumps(record, ensure_ascii=False, sort_keys=True) + '\n'


def build(root, target):
    pins = json.loads(PINS.read_text())
    published = {lang: published_mdn(root, lang) for lang in LANGS}
    target.mkdir(parents=True)
    totals = {}
    accepted = set()
    unique = {}
    with ((target / 'pages.jsonl').open('w') as docs, (target / 'manifest.jsonl').open('w') as manifest,
          (target / 'aliases.jsonl').open('w') as aliases, (target / 'urls.txt').open('w') as urls):
        for key, pin in pins.items():
            counts = Counter()
            for row in pages(root, target, key, pin, published, counts):
                url, lang, body = row['url'], row['lang'], row.pop('body')
                if len(body) < 80 or (lang == 'ja' and not re.search('[ぁ-んァ-ン一-龠]', body)):
                    counts['insufficient_prose'] += 1
                    continue
                if url in accepted:
                    raise ValueError(f'duplicate URL {url}')
                sha = hashlib.sha256(body.encode()).hexdigest()
                scope = key, lang, sha
                if scope in unique:
                    counts['duplicate_body'] += 1
                    aliases.write(line(dict(row, source=key, duplicate_of=unique[scope])))
                    continue
                if key == 'rust_ja' and row['translation_of'] not in accepted:
                    row['translation_of'] = BOOK['en']
                    row['translation_scope'] = 'book'
                unique[scope] = url
                accepted.add(url)
                counts['accepted_' + lang] += 1
                row.update(source=key, revision=pin['sha'], body_sha256=sha,
                           license='CC-BY-SA-2.5' if key.startswith('mdn') else 'MIT')
                if key.startswith('mdn'):
                    row.update(credit='Mozilla Contributors', license_url='https://creativecommons.org/licenses/by-sa/2.5/',
                               changes='Plain text, markup and code blocks removed.')
                docs.write(line(dict(url=url, title=row['title'], body=body, lang=lang)))
                urls.write(url + '\n')
                manifest.write(line(row))
            totals[key] = dict(counts)
    result = dict(sources=totals, urls=len(accepted), pages_sha256=digest(target / 'pages.jsonl'),
                  manifest_sha256=digest(target / 'manifest.jsonl'), aliases_sha256=digest(target / 'aliases.jsonl'),
                  publication_sha256={file.name: digest(file) for file in sorted(root.iterdir())
                                      if file.name.endswith(('.html', '.robots', '.xml.gz'))})
    (target / 'report.json').write_text(json.dumps(result, indent=2) + '\n')
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archives', type=Path)
    parser.add_argument('out', type=Path)
    args = parser.parse_args()
    print(json.dumps(build(args.archives, args.out), indent=2))
