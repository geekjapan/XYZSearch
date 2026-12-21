"""Offline checks for the public manual snapshot builder."""
from collections import Counter
import gzip
import hashlib
import json
from io import BytesIO
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import manual_archives as manuals
else:
    import manual_archives as manuals


class ManualArchives(unittest.TestCase):
    def test_mdn_sitemap_requires_allowed_urls_and_verified_policy(self):
        base = 'https://developer.mozilla.org/en-US/docs/Web/'
        urls = [base + suffix for suffix in ('API/Private', 'API/Public', 'Guide')]
        sitemap = '<urlset>' + ''.join(f'<url><loc>{url}</loc></url>' for url in urls) + '</urlset>'
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'en-us.sitemap.xml.gz').write_bytes(gzip.compress(sitemap.encode()))
            policy = root / 'developer.mozilla.org.robots'
            policy.write_text('User-agent: *\nDisallow: /*/Web/API/*\nAllow: /*/Web/API/Public$')
            self.assertEqual(manuals.published_mdn(root, 'en'), set(urls[1:]))
            for body in ('', '<html>Verification</html>'):
                policy.write_text(body)
                self.assertEqual(manuals.published_mdn(root, 'en'), set())

    def test_published_book_root_must_be_allowed_even_if_title_file_is_allowed(self):
        files = [('LICENSE-MIT', 'License'), ('src/title-page.md', '# Book'),
                 ('src/SUMMARY.md', '[Intro](intro.md)'), ('src/intro.md', '# Intro')]
        pin = dict(repo='owner/book', sha='1', archive_sha256='checksum')
        with tempfile.TemporaryDirectory() as tmp, patch.object(manuals, 'members', return_value=files):
            root = Path(tmp)
            (root / 'toc-en.html').write_text('<a href="title-page.html"></a><a href="intro.html"></a>')
            (root / 'doc.rust-lang.org.robots').write_text('User-agent: *\nDisallow: /book/$')
            with self.assertRaises(ValueError):
                list(manuals.pages(root, root, 'rust_en', pin, {}, Counter()))
            (root / 'doc.rust-lang.org.robots').write_text('User-agent: *\n')
            links = (root / 'toc-en.html').read_text()
            (root / 'toc-en.html').write_text('<meta name=robots content=noindex>' + links)
            self.assertEqual(len(list(manuals.pages(root, root, 'rust_en', pin, {}, Counter()))), 2)
            (root / 'toc-en.html').write_text('<meta name=robots content="none,foo">' + links)
            with self.assertRaises(ValueError):
                list(manuals.pages(root, root, 'rust_en', pin, {}, Counter()))

    def test_only_public_mdn_prose_with_a_traceable_translation(self):
        slug = 'Web/API/Headers'
        url = 'https://developer.mozilla.org/ja/docs/' + slug
        page = """---
title: "Headers: メソッド"
slug: Web/API/Headers
l10n:
  sourceCommit: abcdeabcdeabcdeabcdeabcdeabcdeabcdeabcde
---
ヘッダーについての有用な説明です。 [仕様](https://example.invalid)
<!-- old translation -->
~~~js
secret()
~~~
{{InteractiveExample("another_hidden_example")}}
<pre>not prose</pre>
"""
        self.assertIsNone(manuals.mdn_page(page, 'ja', set()))
        row = manuals.mdn_page(page, 'ja', {url})
        self.assertEqual(row['url'], url)
        self.assertEqual(row['title'], 'Headers: メソッド')
        self.assertEqual(row['body'], 'ヘッダーについての有用な説明です。 仕様')
        self.assertEqual(row['translation_of'], 'https://developer.mozilla.org/en-US/docs/' + slug)
        self.assertEqual(row['source_commit'], 'abcde' * 8)
        self.assertIsNone(manuals.mdn_page(page.replace('slug: Web/', 'slug: Web/../'), 'ja',
                                          {url.replace('Web/', 'Web/../')}))
        self.assertIsNone(manuals.mdn_page(page.replace('l10n:', 'draft: true\nl10n:'), 'ja', {url}))

    def test_book_uses_only_both_approved_tocs(self):
        files = {'src/SUMMARY.md': '[Into](ch01-foo.md)\n[Not published](ch02-bar.md)',
                 'src/title-page.md': '# Book title\nChapter list',
                 'src/ch01-foo.md': '# Foo\n<!--old-->\nActual text',
                 'src/ch02-bar.md': '# Bar\nUnpublished text',
                 'src/not-a-chapter.md': '# Personal notes'}
        rows = list(manuals.book_pages(files, 'en', {'ch01-foo.html', 'title-page.html'}, Counter()))
        self.assertEqual([row['url'] for row in rows],
                         ['https://doc.rust-lang.org/book/',
                          'https://doc.rust-lang.org/book/ch01-foo.html'])
        self.assertNotIn('Not published', rows[0]['body'])
        self.assertIn('Actual text', rows[1]['body'])
        self.assertNotIn('old', rows[1]['body'])

    def test_official_site_only_links_present_translated_sections(self):
        files = {'locales/en-US/homepage.ftl': 'tagline = A useful language.',
                 'locales/en-US/learn.ftl': '## learn/index.hbs\nlearn-page-title = Learn\n'
                     'learn-intro = First paragraph.\n   More text.\n'
                     '## learn/get-started.hbs\nlearn-get-started-page-title = Hidden',
                 'locales/en-US/common.ftl': 'getting-started = Getting started'}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'rust-en.html').write_text(
                '<title>Rust</title><a href="/learn">Learn</a><a href="/policies">Policy</a>')
            (root / 'rust-lang.org.robots').write_text('User-agent: *\n')
            rows = list(manuals.website(files, 'en', root))
            self.assertEqual([row['url'] for row in rows],
                             ['https://rust-lang.org/', 'https://rust-lang.org/learn'])
            self.assertIn('More text.', rows[1]['body'])
            self.assertNotIn('Hidden', rows[1]['body'])
            (root / 'rust-lang.org.robots').write_text('User-agent: *\nDisallow: /learn\n')
            self.assertEqual(len(list(manuals.website(files, 'en', root))), 1)
            # docs/manuals.md records HTTP 404 as this single empty host file.
            (root / 'rust-lang.org.robots').write_bytes(b'')
            self.assertEqual(len(list(manuals.website(files, 'en', root))), 2)

            for meta in ('<meta name=robots content="none,follow">', '<meta name=XYZSearch content=nosnippet>',
                         '<meta name=robots content="MAX-SNIPPET:15">'):
                with self.subTest(meta=meta):
                    (root / 'rust-en.html').write_text(f'<title>Rust</title>{meta}')
                    with self.assertRaises(ValueError):
                        list(manuals.website(files, 'en', root))

    def test_alternate_paths_retain_translation_origin_and_license(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pins = root / 'sources.json'
            pins.write_text(json.dumps(dict(mdn_en={'sha': '1'}, mdn_ja={'sha': '2'})))
            en = 'https://developer.mozilla.org/en-US/docs/Web/API/'
            ja = 'https://developer.mozilla.org/ja/docs/Web/API/'
            guide = dict(url=en + 'Guide', lang='en', path='guide.md', title='Guide', body='Useful prose. ' * 10)
            recordings = [[guide, dict(guide, url=en + 'Old', path='old.md')],
                          [dict(guide, url=ja + 'Old', lang='ja', path='ja.md',
                                translation_of=en + 'Old', body='資料の日本語訳を掲載します。' * 10)]]
            out = root / 'out'
            with (patch.object(manuals, 'PINS', pins), patch.object(manuals, 'published_mdn'),
                  patch.object(manuals, 'pages', side_effect=recordings)):
                summary = manuals.build(root, out)
            self.assertEqual(summary['urls'], 2)
            self.assertEqual((out / 'urls.txt').read_text().splitlines(), [en + 'Guide', ja + 'Old'])
            rows = [json.loads(line) for line in (out / 'manifest.jsonl').read_text().splitlines()]
            self.assertEqual(rows[1]['translation_of'], en + 'Old')
            self.assertEqual(rows[1]['license'], 'CC-BY-SA-2.5')
            alias = json.loads((out / 'aliases.jsonl').read_text())
            self.assertEqual((alias['url'], alias['duplicate_of']), (en + 'Old', en + 'Guide'))

    def test_no_archive_extraction_or_cross_project_members(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root, 'fixture.tar.gz')
            with tarfile.open(path, 'w:gz') as archive:
                member = tarfile.TarInfo('wrong-root/src/demo.md')
                member.size = 1
                archive.addfile(member, BytesIO(b'x'))
            with self.assertRaisesRegex(ValueError, 'checksum'):
                list(manuals.members(path, 'book-sha', '0' * 64, 'src/.+'))
            checksum = hashlib.sha256(path.read_bytes()).hexdigest()
            with self.assertRaisesRegex(ValueError, 'archive path'):
                list(manuals.members(path, 'book-sha', checksum, 'src/.+'))


if __name__ == '__main__':
    unittest.main()
