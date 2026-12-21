"""Convert matching English and Japanese Python HTML ZIPs to UTF-8 JSON Lines."""
import argparse
from html.parser import HTMLParser
import json
import os
from pathlib import Path
import re
import sys
from tempfile import NamedTemporaryFile
from zipfile import BadZipFile, ZipFile

BASE = {'en': 'https://docs.python.org/3/', 'ja': 'https://docs.python.org/ja/3/'}
MAX_HTML_BYTES = 2 * 1024 * 1024
MAX_ARCHIVE_BYTES = 128 * 1024 * 1024
MANUAL = re.compile(
    r'(?:glossary|(?:library|tutorial|howto|using|c-api|reference|faq|extending|'
    r'builtins|installing|distributing)/[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)*)\.html')
VOID = set('area base br col embed hr img input link meta param source track wbr'.split())
IGNORE = set('nav menu script style template noscript svg'.split())
BLOCK = set('br div dt dd h1 h2 h3 h4 h5 h6 hr li p pre section td th tr'.split())
HIDDEN = re.compile(r'\b(?:display\s*:\s*none|visibility\s*:\s*hidden)\b', re.I)


class Article(HTMLParser):
    def __init__(self):
        super().__init__()
        self.stack = [('', 'outside')]
        self.lang = None
        self.exclude = False
        self.text = {'title': [], 'body': []}

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        role = attrs.get('role')
        parent, target = self.stack[-1]
        if tag == 'html':
            self.lang = attrs.get('lang')
        if tag == 'meta':
            if (attrs.get('http-equiv') or '').lower() == 'refresh':
                self.exclude = True
            if (attrs.get('name') or '').lower() == 'robots':
                rules = (attrs.get('content') or '').lower()
                if re.search(r'\b(noindex|none)\b', rules):
                    self.exclude = True
        if (target == 'hidden' or tag in IGNORE or role in ('navigation', 'menu')
                or 'hidden' in attrs or attrs.get('aria-hidden') == 'true'
                or HIDDEN.search(attrs.get('style') or '')):
            target = 'hidden'
        elif tag == 'title' and parent == 'head':
            target = 'title'
        elif tag == 'main' or role == 'main':
            target = 'body'
        if tag in BLOCK and target == 'body':
            self.text['body'].append(' ')
        if tag not in VOID:
            self.stack.append((tag, target))

    def handle_endtag(self, tag):
        if tag not in VOID:
            name, target = self.stack.pop()
            if name != tag:
                raise ValueError(f'Unexpected closing tag {tag}')
            if tag in BLOCK and target == 'body':
                self.text['body'].append(' ')

    def handle_data(self, data):
        target = self.stack[-1][1]
        if target in self.text:
            self.text[target].append(data)

    def extract(self, data, lang, name):
        self.feed(data.decode('utf-8'))
        self.close()
        if self.exclude:
            return None
        if len(self.stack) != 1 or self.lang != lang:
            raise ValueError(f'{name} must be complete HTML in {lang}')
        title = ' '.join(''.join(self.text['title']).split())
        body = ' '.join(''.join(self.text['body']).replace('¶', '').split())
        if not body or (lang == 'ja' and not re.search(r'[ぁ-んァ-ヺ一-鿿]', body)):
            return None
        return dict(url=BASE[lang] + name, lang=lang, title=title, body=body)


def write_archive(path, lang, output, release=None):
    written = set()
    with ZipFile(path) as archive:
        entries = archive.infolist()
        if len(set(archive.namelist())) != len(entries):
            raise ValueError(f'Duplicate entries in {path}')
        if sum(entry.file_size for entry in entries) > MAX_ARCHIVE_BYTES:
            raise ValueError(f'Oversize archive {path}')
        for entry in entries:
            parts = entry.orig_filename.removesuffix('/').split('/')
            if any(p in ('.', '..') or not re.fullmatch(r'[\w.-]+', p) for p in parts):
                raise ValueError(f'Unsafe ZIP path in {path}')
            root, _, name = entry.filename.partition('/')
            if not MANUAL.fullmatch(name):
                continue
            if entry.file_size > MAX_HTML_BYTES:
                raise ValueError(f'Oversize article {name} in {path}')
            record = Article().extract(archive.read(entry), lang, name)
            if not record:
                continue
            version = re.search(r' — Python (3\.\d+)\.(\d+) (?:documentation|ドキュメント)$',
                                record['title'])
            if not version or root != f'python-{version[1]}-docs-html':
                raise ValueError(f'Invalid Python version in {entry.filename}')
            current = f'{version[1]}.{version[2]}'
            if release and current != release:
                raise ValueError(f'Expected Python {release}, got {current} in {name}')
            release = current
            print(json.dumps(record, ensure_ascii=False), file=output)
            written.add(name)
    if 'tutorial/index.html' not in written:
        raise ValueError(f'Missing {lang} tutorial/index.html in {path}')
    return len(written), release


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--en', type=Path, required=True)
    parser.add_argument('--ja', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True, help='New JSON Lines file')
    args = parser.parse_args()
    try:
        with NamedTemporaryFile('w', encoding='utf-8', dir=args.output.parent) as output:
            en, release = write_archive(args.en, 'en', output)
            ja, _ = write_archive(args.ja, 'ja', output, release)
            output.flush()
            os.fsync(output.fileno())
            os.link(output.name, args.output)
    except (BadZipFile, OSError, ValueError) as error:
        parser.error(str(error))
    print(f'Python {release} en={en} ja={ja}', file=sys.stderr)


if __name__ == '__main__':
    main()
