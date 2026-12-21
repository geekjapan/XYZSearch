"""Exercise the offline converter with a small, synthetic Boost release."""
import bz2
import hashlib
from io import BytesIO
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import boost_archives as boost
else:
    import boost_archives as boost


BASE = 'https://www.boost.org/doc/libs/1_93_0/'
GUIDE = 'doc/html/socket.html'
TEXT = ('The receiving end keeps the connection open until the application has '
        'consumed every pending message on the socket.')
LICENSE = b'A test license\n'
FOOTER = ('<div class="copyright-footer">Copyright 2026 Example Authors'
          '<p>Distributed under the Boost Software License, Version 1.0.</p></div>')


def document(text=TEXT, *, title='Socket guide', head='', footer=FOOTER):
    return (f'<html><head><title>{title}</title>{head}</head><body>'
            f'<div class="section"><h2>{title}</h2><p>{text}</p></div>{footer}</body></html>')


class BoostArchives(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / 'out'
        self.robots = self.root / 'www.boost.org.robots'
        self.robots.write_text('User-agent: *\nDisallow:\n')
        self.reference = self.root / 'boost-reference'
        self.reference.write_text(document('<a href="reference/api.html">API</a>'))
        self.files = {
            'LICENSE_1_0.txt': LICENSE,
            'index.html': f'<a href="{GUIDE}">Guide</a>',
            'doc/html/boost_asio/reference.html': self.reference.read_text(),
            GUIDE: document(),
        }

    def build(self, tamper=None, multistream=False):
        path = self.root / 'boost_1_93_0.tar.bz2'
        with tarfile.open(path, 'w:bz2') as archive:
            for name, value in self.files.items():
                info = tarfile.TarInfo('boost_1_93_0/' + name)
                data = value.encode() if isinstance(value, str) else value
                info.size = len(data)
                archive.addfile(info, BytesIO(data))
        if multistream:
            raw = bz2.decompress(path.read_bytes())
            path.write_bytes(bz2.compress(raw[:1024]) + bz2.compress(raw[1024:]))
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        (self.root / 'boost-release').write_text(
            '<a href="/doc/libs/1_93_0/">Release</a>'
            '<a href="https://archives.boost.io/release/1.93.0/source/boost_1_93_0.tar.bz2">Archive</a>'
            f'<input value="{digest}">')
        (self.root / 'archives.boost.io.404').write_text('404 Not Found')
        pins = json.loads(boost.PINS.read_text())
        pins['archive']['sha256'] = digest
        pins['license_sha256'] = hashlib.sha256(LICENSE).hexdigest()
        for name, pin in pins['publication'].items():
            pin['sha256'] = hashlib.sha256((self.root / name).read_bytes()).hexdigest()
        fixture = self.root / 'sources.json'
        fixture.write_text(json.dumps(pins))
        with patch.object(boost, 'PINS', fixture):
            if tamper:
                tamper(path)
            return boost.build(path, self.root, self.out)

    def test_converts_visible_prose_and_preserves_attribution(self):
        self.files[GUIDE] = document(
            TEXT.replace('socket', '<code>socket</code>') +
            '</p><pre>implementation();</pre><nav><p>Next page</p></nav><p>')
        report = self.build()
        page = json.loads((self.out / 'pages.jsonl').read_text())
        self.assertEqual(page, dict(url=BASE + GUIDE, title='Socket guide', body=TEXT, lang='en'))
        entry = json.loads((self.out / 'manifest.jsonl').read_text())
        self.assertEqual(entry['url'], BASE + GUIDE)
        self.assertEqual(entry['path'], GUIDE)
        self.assertEqual(entry['body_sha256'], hashlib.sha256(TEXT.encode()).hexdigest())
        self.assertEqual(entry['license'], 'BSL-1.0')
        self.assertIn('Copyright 2026 Example Authors', entry['credit'])
        self.assertEqual((self.out / 'LICENSE_1_0.txt').read_bytes(), LICENSE)
        for name in ('manifest', 'pages'):
            data = (self.out / (name + '.jsonl')).read_bytes()
            self.assertEqual(report[name + '_sha256'], hashlib.sha256(data).hexdigest())

    def test_refuses_changed_archive_and_leaves_no_candidate(self):
        with self.assertRaises(ValueError):
            self.build(lambda path: path.write_bytes(path.read_bytes() + b'altered'))
        self.assertFalse(self.out.exists())

    def test_only_uses_published_documentation_and_checks_each_link(self):
        self.robots.write_text('User-agent: XYZSearch\nDisallow: /*/blocked.html\n')
        denied = ('blocked', 'hidden', 'redirect', 'canonical', 'private', 'offsite', 'orphan')
        for name in denied:
            self.files[f'doc/html/{name}.html'] = document(title=name)
        self.files['doc/html/hidden.html'] = document(head='<meta name="robots" content="NoIndex">')
        self.files['doc/html/redirect.html'] = document(head='<meta http-equiv="Refresh" content="0">')
        self.files['doc/html/canonical.html'] = document(head='<link rel="canonical" href="elsewhere.html">')
        self.files['libs/asio/example/sample.html'] = document()
        self.files['index.html'] += (
            '<a href="doc/html/blocked.html">deny</a><a href="doc/html/hidden.html">hidden</a>'
            '<a href="doc/html/redirect.html">redirect</a><a href="doc/html/canonical.html">mirror</a>'
            '<a href="doc/html/private.html" rel="nofollow">private</a>'
            '<a href="https://other.invalid/doc/html/offsite.html">external</a>'
            '<a href="libs/asio/example/sample.html">sample</a>')
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['url'], BASE + GUIDE)
        report = json.loads((self.out / 'report.json').read_text())
        self.assertEqual(report['sources']['boost']['blocked'], 1)
        self.assertEqual(report['sources']['boost']['unlinked'], 3)

    def test_accepts_a_release_with_concatenated_bzip2_streams(self):
        self.build(multistream=True)
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['body'], TEXT)

    def test_reference_article_and_link_targets_must_match_the_published_sample(self):
        self.files['doc/html/boost_asio/reference.html'] = document(
            '<a href="reference/unpublished.html">API</a>')
        with self.assertRaises(ValueError):
            self.build()
        self.assertFalse(self.out.exists())

    def test_requires_document_rights_and_never_uses_the_theme_license(self):
        self.files[GUIDE] = document(footer='', head=(
            '<style>/* Copyright 2026 CSS Designer. '
            'Distributed under the Boost Software License, Version 1.0. */</style>'))
        self.files['index.html'] += '<a href="libs/sample/doc/guide.html">Terms</a>'
        self.files['libs/sample/doc/guide.html'] = document(
            footer='<!-- Copyright 2026 Guide Editors. '
                   'Distributed under the Boost Software License, Version 1.0. -->')
        report = self.build()
        self.assertEqual(report['sources']['boost']['unverified_rights'], 1)
        entry = json.loads((self.out / 'manifest.jsonl').read_text())
        self.assertEqual(entry['url'], BASE + 'libs/sample/doc/guide.html')
        self.assertIn('2026 Guide Editors', entry['credit'])

    def test_counts_explanations_without_code_symbols_tables_or_navigation(self):
        for name, body in {
            'symbol': 'A result. <code>boost::' + ('value_type_' * 10) + '</code>',
            'header': 'Checks the state.</p><p>Defined in header &lt;boost/' + 'library/' * 12 + 'value.hpp&gt;',
            'table': 'Member list.</p><table><tr><td><p>' + TEXT + '</p></td></tr></table><p>',
            'toc': 'See references.</p><div class="toc"><p>' + TEXT + '</p></div><p>',
            'only_code': 'Example.</p><pre>' + TEXT + '</pre><p>',
            'rights': 'Short note.</p><p class="copyright">' + TEXT,
            'repeat': 'The sender is busy.</p><p>' * 10,
            'hidden': 'Short note.</p><p hidden>' + TEXT,
            'index': TEXT,
        }.items():
            self.files['index.html'] += f'<a href="doc/html/{name}.html">{name}</a>'
            self.files[f'doc/html/{name}.html'] = document(body)
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['url'], BASE + GUIDE)

    def test_exact_and_near_duplicates_share_one_representative(self):
        for name, text in {
            'copy-socket': TEXT.lower(),
            'overload1': TEXT.replace('socket.', 'stream.'),
            'overload2': TEXT.replace('message', '<code>packet_type</code> message'),
            'timeout': ('A deadline limits the time spent waiting for missing data. When it expires '
                        'the operation stops and the caller can retry.'),
        }.items():
            self.files['index.html'] += f'<a href="doc/html/{name}.html">{name}</a>'
            self.files[f'doc/html/{name}.html'] = document(text, title=name)
        report = self.build()
        self.assertEqual(report['urls'], 2)
        aliases = [json.loads(row) for row in (self.out / 'aliases.jsonl').read_text().splitlines()]
        self.assertEqual(len(aliases), 3)
        self.assertEqual({a['duplicate_of'] for a in aliases}, {BASE + GUIDE})

    def test_rejects_mixed_terms_even_if_a_boost_notice_is_present(self):
        self.files[GUIDE] = document(footer=FOOTER.replace(
            '</div>', '<p>Other parts under the following license: Permission to copy.</p></div>'))
        self.files['doc/html/valid.html'] = document()
        self.files['index.html'] += '<a href="doc/html/valid.html">Valid guide</a>'
        report = self.build()
        self.assertEqual(report['sources']['boost']['unverified_rights'], 1)
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['url'],
                         BASE + 'doc/html/valid.html')

    def test_recovers_legacy_explanations_and_windows_punctuation(self):
        name = 'libs/preprocessor/doc/ref/example_macro.html'
        self.files['index.html'] = f'<a href="{name}">Macro</a>'
        self.files[name] = ('<html><head><title>TEST_MACRO</title></head><body>'
                            '<div>The macro accepts an integer and returns a token.</div>'
                            '<div class="code">TEST_MACRO(x)</div>'
                            '<dl><dd>Nested expansions are evaluated before the outer expression.</dd></dl>'
                            '<div>Empty input – a single delimiter – is allowed.</div>'
                            '<hr><div>© Copyright 2026 Other Editors</div>'
                            '<p>Distributed under the Boost Software License, Version 1.0.</p>'
                            '</body></html>').encode('cp1252')
        self.build()
        page = json.loads((self.out / 'pages.jsonl').read_text())
        self.assertIn('Empty input – a single delimiter – is allowed.', page['body'])
        self.assertNotIn('Copyright', page['body'])
        self.assertNotIn('TEST_MACRO', page['body'])
        self.assertIn('Other Editors', json.loads((self.out / 'manifest.jsonl').read_text())['credit'])

    def test_ignores_navigation_and_meta_pages_even_with_full_paragraphs(self):
        for name, page in {
            'links': document(f'<a href="socket.html">{TEXT}</a>'),
            'menu': document(f'</p><div class="toc2"><p>{TEXT}</p></div><p>'),
            'hidden': document(f'</p><p style="display: none">{TEXT}'),
            'notes': document(title='Chapter 3. Release notes'),
            'test': document(title='Extended examples'),
            'credit': document(title='Acknowledgements'),
        }.items():
            self.files['index.html'] += f'<a href="doc/html/{name}.html">{name}</a>'
            self.files[f'doc/html/{name}.html'] = page
        report = self.build()
        self.assertEqual(report['urls'], 1)
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['url'], BASE + GUIDE)
        self.assertEqual((self.out / 'aliases.jsonl').read_text(), '')

    def test_generated_pages_require_their_own_in_archive_source_and_grant(self):
        self.files['index.html'] = ''
        path = 'boost/json/reader.hpp'
        self.files[path] = ('// Copyright 2025 Example Authors\n'
                            '// Distributed under the Boost Software License, Version 1.0.\n')
        for label, library, source in [('valid', 'json', path), ('missing', 'json', 'boost/json/other.hpp'),
                                       ('wrong', 'int128', path), ('unlicensed', 'json', 'boost/json/empty.hpp')]:
            name = f'libs/json/doc/html/ref/{label}.html'
            self.files['index.html'] += f'<a href="{name}">Reader</a>'
            self.files[name] = document(footer=(
                f'<a href="https://github.com/boostorg/{library}/edit/develop/include/{source}">Edit</a>'))
        self.files['boost/json/empty.hpp'] = '// Copyright 2025 Example Authors\n'
        report = self.build()
        self.assertEqual(report['sources']['boost']['unverified_rights'], 3)
        entry = json.loads((self.out / 'manifest.jsonl').read_text())
        self.assertEqual(entry['path'], 'libs/json/doc/html/ref/valid.html')
        self.assertEqual(entry['credit_path'], path)
        self.assertIn('Copyright 2025 Example Authors', entry['credit'])

    def test_dynamic_bitset_requires_a_local_header_declaration(self):
        prefix = 'libs/dynamic_bitset/doc/html/dynamic_bitset/reference/boost/'
        self.files['index.html'] = f'<a href="{prefix}read.html">Read</a><a href="{prefix}load.html">Load</a>'
        header = 'boost/dynamic_bitset/dynamic_bitset.hpp'
        self.files[header] = ('// Copyright 2025 Example Authors\n'
                              '// Distributed under the Boost Software License, Version 1.0.\n')
        self.files[prefix + 'read.html'] = document(
            TEXT + f'</p><p>Declared in <code>&lt;{header}&gt;</code>', footer='')
        self.files[prefix + 'load.html'] = document(footer='')
        report = self.build()
        self.assertEqual(report['urls'], 1)
        self.assertEqual(json.loads((self.out / 'manifest.jsonl').read_text())['credit_path'], header)
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['body'], TEXT)

    def test_contents_sidebar_with_optional_end_tags_is_not_the_article(self):
        page = document().replace(
            '<body>', '<body class="article toc2 toc-left"><div class="toc2">'
                      '<ul><li>Guide index<li>More navigation titles</ul></div>')
        self.files[GUIDE] = page
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['body'], TEXT)

    def test_removed_code_and_credits_cannot_complete_a_short_page(self):
        self.files['index.html'] += '<a href="doc/html/minimal.html">Summary</a>'
        self.files['doc/html/minimal.html'] = document(
            'Marks a stream as ready.</p><p>Boost Software License, version 1.0</p>'
            '<p>Copyright 2020 Example Team</p><p>'
            'Use the following declaration to associate a callback with the operation:'
            '</p><pre>set_handler(foo);</pre><p>')
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['url'], BASE + GUIDE)

    def test_inline_markup_cannot_disguise_an_overload(self):
        phrase = 'The application stores every message until its owner reads it.'
        self.files[GUIDE] = document(f'{TEXT} {phrase}')
        self.files['index.html'] += '<a href="doc/html/overload.html">See overload</a>'
        self.files['doc/html/overload.html'] = document(TEXT + ' <code>' +
                                                        phrase.replace('it.', 'them.') + '</code>')
        self.assertEqual(self.build()['urls'], 1)

    def test_rejects_invalid_archive_members_and_changed_license(self):
        self.files['doc/html/../manual.html'] = document()
        with self.assertRaises(ValueError):
            self.build()
        self.assertFalse(self.out.exists())
        del self.files['doc/html/../manual.html']
        self.files['LICENSE_1_0.txt'] = b'different grant'
        with self.assertRaises(ValueError):
            self.build()
        self.assertFalse(self.out.exists())

    def test_rejects_failed_publication_checks_and_preserves_existing_output(self):
        for policy in ('', '<html>Challenge</html>', 'User-agent: *\nDisallow: /doc/libs/'):
            self.robots.write_text(policy)
            with self.assertRaises(ValueError):
                self.build()
            self.assertFalse(self.out.exists())
        self.robots.write_text('User-agent: *\nDisallow:\n')
        with self.assertRaises(ValueError):
            self.build(lambda _: self.reference.write_text('<p>updated HTML</p>'))
        self.out.mkdir()
        marker = self.out / 'marker'
        marker.write_text('existing')
        with self.assertRaises(FileExistsError):
            self.build()
        self.assertEqual(marker.read_text(), 'existing')

    def test_removes_title_markup_but_keeps_template_arguments(self):
        self.files[GUIDE] = document(title='Guide to <code class="type">channel&lt;T&gt;</code>')
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['title'], 'Guide to channel<T>')

    def test_retains_page_and_header_copyright_when_the_grant_is_in_the_header(self):
        page = 'libs/vmd/doc/html/doxygen/reference/macro.html'
        self.files['index.html'] = f'<a href="{page}">Macro</a>'
        self.files[page] = document(
            TEXT, footer='<div class="copyright-footer">Copyright 2020 Reference Group</div>',
            head='').replace('<h2>', '<pre><a title="Header &lt;boost/vmd/macro.hpp&gt;">Header</a></pre><h2>')
        self.files['boost/vmd/macro.hpp'] = (
            '// Copyright 2019 Compiler Team\n'
            '// Use, modification and distribution are subject to the Boost Software License,\n'
            '// Version 1.0.')
        self.build()
        entry = json.loads((self.out / 'manifest.jsonl').read_text())
        self.assertEqual(entry['credit_path'], 'boost/vmd/macro.hpp')
        self.assertIn('Copyright 2020 Reference Group', entry['credit'])
        self.assertIn('Copyright 2019 Compiler Team', entry['credit'])

    def test_keeps_distinct_metadata_and_inline_copyright_notices(self):
        self.files[GUIDE] = document(
            head='<meta name="copyright" content="Copyright 2000 Manual Authors">',
            footer='<!-- Distributed under the Boost --><!-- Software License, Version 1.0. -->'
                   + '<!-- Copyright 2010 Editors. Distributed under the Boost Software License, Version 1.0. -->' * 2)
        self.build()
        credit = json.loads((self.out / 'manifest.jsonl').read_text())['credit']
        self.assertIn('Copyright 2000 Manual Authors', credit)
        self.assertEqual(credit.count('Copyright 2010 Editors'), 1)

    def test_generated_summaries_cannot_double_count_prose_with_a_more_link(self):
        repeated = 'The sender stops after the queue reaches its limit.'
        for filename, contents in [
            ('details', repeated + ' <a href="#full">More...</a></p><p>' + repeated),
            ('crossref', repeated + '</p><p>See here for more information about the documentation.'),
        ]:
            self.files['index.html'] += f'<a href="doc/html/{filename}.html">See</a>'
            self.files[f'doc/html/{filename}.html'] = document(contents)
        self.assertEqual(self.build()['urls'], 1)

    def test_a_conflicting_header_cannot_supply_a_grant(self):
        route = 'libs/json/doc/html/ref/data.html'
        self.files['index.html'] += f'<a href="{route}">Data</a>'
        self.files[route] = document(footer=(
            '<a href="https://github.com/boostorg/json/edit/develop/include/boost/json/data.hpp">Edit</a>'))
        self.files['boost/json/data.hpp'] = (
            '// Copyright 2025 Example Authors\n'
            '// Distributed under the Boost Software License, Version 1.0.\n'
            '// Some data is provided under the following license: MIT License.')
        self.assertEqual(self.build()['sources']['boost']['unverified_rights'], 1)


if __name__ == '__main__':
    unittest.main()
