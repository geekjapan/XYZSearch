import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from zipfile import ZipFile, ZipInfo
import zlib

if __package__:
    from .developer_archives import build
else:
    from developer_archives import build


class DeveloperArchivesTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.target = self.root / 'candidate'
        self.site = dict(reader='sphinx', base='https://numpy.org/doc/2.5/', archive='numpy.zip',
                         root='', revision='2.5', lang='en', catalog='numpy.inv', notice='numpy.LICENSE',
                         credit='NumPy Developers', license='BSD-3-Clause', license_url='https://numpy.org/license',
                         scope=['reference/'])
        (self.root / 'numpy.org.robots').write_text('User-agent: *\nDisallow: /doc/*/blocked.html$')
        (self.root / 'numpy.LICENSE').write_text('Redistribution terms\n')

    def convert(self, site=None, **files):
        pins = {p.name: dict(sha256=hashlib.sha256(p.read_bytes()).hexdigest(), status=200,
                             url='https://numpy.org/' + ('robots.txt' if p.suffix == '.robots' else p.name))
                for p in self.root.iterdir() if p.is_file()}
        pins.update(files)
        return build(self.root, self.target, {'files': pins, 'sources': {'sample': site or self.site}})

    def inventory(self, pages, suffix='.html'):
        data = '\n'.join(f'{p} std:doc -1 {p}{suffix} {title}' for p, title in pages.items())
        header = b'# Sphinx inventory version 2\n# Project: NumPy\n# Version: 2.5\n# compressed using zlib.\n'
        (self.root / 'numpy.inv').write_bytes(header + zlib.compress(data.encode()))

    def test_only_published_visible_content_with_credit_and_no_aliases(self):
        self.inventory({f'reference/{name}': name for name in ('add', 'alias', 'blocked', 'secret', 'short')})
        text = 'Add corresponding elements of two arrays. Broadcasting matches compatible dimensions automatically.'
        with ZipFile(self.root / 'numpy.zip', 'w') as archive:
            for page in ('add', 'alias', 'blocked', 'secret', 'short', 'unlisted'):
                meta = '<meta name="robots" content="noindex">' if page == 'secret' else ''
                body = page if page == 'short' else text
                archive.writestr(f'reference/{page}.html',
                                 f'{meta}<nav>skip</nav><article><h1>{page}</h1><script>skip</script>'
                                 f'<div hidden>skip</div><pre>skip</pre><p>{body}</p></article>')
        result = self.convert()
        self.assertEqual(result['urls'], 1)
        self.assertEqual(result['sources']['sample']['duplicate_body'], 1)
        self.assertEqual(result['sources']['sample']['blocked'], 1)
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row, dict(title='add', body=text, url='https://numpy.org/doc/2.5/reference/add.html', lang='en'))
        attribution = json.loads((self.target / 'manifest.jsonl').read_text())
        self.assertEqual(attribution['body_sha256'], hashlib.sha256(text.encode()).hexdigest())
        self.assertEqual(attribution['path'], 'reference/add.html')
        self.assertEqual(attribution['credit'], 'NumPy Developers')
        self.assertEqual((self.target / attribution['notice']).read_text(), 'Redistribution terms\n')
        self.assertEqual(json.loads((self.target / 'aliases.jsonl').read_text())['duplicate_of'], row['url'])

    def test_restricted_pages_never_enter_the_index_or_aliases(self):
        metadata = {
            'public': '<meta name="description" content="nosnippet"><meta name="robots" content="index">',
            'snippet': '<meta name=robots content=nosnippet>',
            'zero': '<meta name="robots" content="max-snippet:0">',
            'limit': '<META CONTENT="follow, MAX-SNIPPET: 15" NAME="XYZSearch">',
            'compound': '<meta name="robots" content="none,foo">',
            'encoded': '<meta name="robots" content="no&#115;nippet">',
            'archive': '<meta name=robots content=noarchive>',
            'redirect': '<meta http-equiv=Refresh>',
        }
        self.inventory({f'reference/{name}': name for name in [*metadata, 'wrapper']})
        text = 'Add corresponding elements of two arrays. Broadcasting matches compatible dimensions automatically.'
        with ZipFile(self.root / 'numpy.zip', 'w') as archive:
            for name, meta in metadata.items():
                label = 'public' if name == 'compound' else name
                archive.writestr(f'reference/{name}.html', f'{meta}<article><p>{label} {text}</p></article>')
            archive.writestr('reference/wrapper.html', f'<div DATA-NOSNIPPET><article>Private {text}</article></div>')
        self.convert()
        titles = [json.loads(line)['title'] for line in (self.target / 'pages.jsonl').read_text().splitlines()]
        self.assertEqual(titles, ['public'])
        self.assertEqual((self.target / 'aliases.jsonl').read_text(), '')

    def test_repeated_alias_url_is_rejected(self):
        text = 'Understand how containers create processes that are isolated from the rest of the host operating system.'
        urls = ['engine/main/', 'engine/alias/']
        files = {f'content/manuals/engine/{slug}.md': f'---\ntitle: {slug}\nurl: {url}\n---\n{text}'
                 for slug, url in zip(['first', 'second', 'third'], [*urls, urls[-1]])}
        site = self.archive(files, urls)
        with self.assertRaisesRegex(ValueError, 'Duplicate URL'):
            self.convert(dict(site, reader='docker', scope=['engine/']))


    def test_changed_input_fails_before_output_is_created(self):
        with self.assertRaises(ValueError):
            self.convert(**{'numpy.LICENSE': {'sha256': '0' * 64}})
        self.assertFalse(self.target.exists())

    def test_archive_traversal_and_links_are_not_documents(self):
        for name in ('../escape', 'reference/link.html'):
            with self.subTest(name=name):
                self.target = self.root / Path(name).name
                self.inventory({'reference/link': 'link'})
                entry = ZipInfo(name)
                if name.endswith('html'):
                    entry.external_attr = 0o120777 << 16
                with ZipFile(self.root / 'numpy.zip', 'w') as archive:
                    archive.writestr(entry, 'data')
                with self.assertRaises(ValueError):
                    self.convert()
                self.assertFalse((self.target / 'report.json').exists())

    def test_truncated_inventory_is_rejected(self):
        self.inventory({'reference/add': 'add'})
        path = self.root / 'numpy.inv'
        path.write_bytes(path.read_bytes()[:-1])
        with self.assertRaises(ValueError):
            self.convert()

    def archive(self, files, urls):
        from io import BytesIO
        import tarfile
        with tarfile.open(self.root / 'site.tar.gz', 'w:gz') as archive:
            for name, text in files.items():
                entry = tarfile.TarInfo('docs/' + name)
                data = text.encode()
                entry.size = len(data)
                archive.addfile(entry, BytesIO(data))
        entries = ''.join(f'<url><loc>https://numpy.org/doc/2.5/{url}</loc></url>' for url in urls)
        (self.root / 'site.xml').write_text(f'<urlset>{entries}</urlset>')
        return dict(self.site, archive='site.tar.gz', root='docs/', catalog='site.xml')

    def test_postgres_checks_sitemap_and_removes_navigation(self):
        text = 'Select the rows that match all of the supplied conditions using the WHERE clause of the query.'
        page = f'<title>SELECT</title><body><div class="navheader">Prev</div><p>{text}</p></body>'
        site = self.archive({'sql-select.html': page, 'unpublished.html': page}, ['sql-select.html'])
        self.convert(dict(site, reader='postgres'))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['title'], 'SELECT')
        self.assertEqual(row['body'], text)
        self.assertEqual(row['url'], 'https://numpy.org/doc/2.5/sql-select.html')

    def test_ruby_resolves_public_version_and_joins_overloads(self):
        one = '引数で与えられた検索対象の文字列を調べて、指定された条件を満たすかどうかを返します。'
        two = '引数を二つ指定したときは対象の範囲を先に限定し、指定された文字をその範囲から検索します。'
        raw = f"""# class String
## Instance Methods
### def include?(other)
#%since 4.1
開発中の機能
#%else
{one}
#%end
### def include?(other, start)
{two}
### def unpublished()
{one}{two}
"""
        suffix = 'method/String/i/include=3f.html'
        old = '---\nuntil: "4.0"\n---\n' + raw
        site = self.archive({'manual/api/_builtin/String.md': raw, 'manual/api/old.md': old}, [suffix])
        self.convert(dict(site, reader='ruby', lang='ja'))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['url'], self.site['base'] + suffix)
        self.assertEqual(row['title'], 'String#include?')
        self.assertEqual(row['body'], one + ' ' + two)

    def test_markdown_sources_require_public_paths_and_exclude_drafts(self):
        text = 'Understand how the container runtime manages the process and filesystem of a running container.'
        raw = '---\ntitle: Containers\n---\n' + text
        draft = raw.replace('title:', 'draft: true\ntitle:')
        site = self.archive({'content/manuals/engine/_index.md': raw, 'content/manuals/engine/draft.md': draft,
                             'content/manuals/engine/not-listed.md': raw}, ['engine/', 'engine/draft/'])
        self.convert(dict(site, reader='docker', scope=['engine/']))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['url'], self.site['base'] + 'engine/')
        self.assertEqual(row['body'], text)

    def test_go_strips_legacy_html_extension_and_omits_templates(self):
        text = 'In this tutorial you will install the programming language and build a command using modules.'
        page = '<!--{"Title": "Get started"}--><p>' + text + '</p>{{template "download"}}'
        site = self.archive({'_content/doc/tutorial/start.html': page}, [])
        (self.root / 'site.xml').write_text('<a href="/doc/tutorial/start.html">A tutorial</a>')
        self.convert(dict(site, reader='go'))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['title'], 'Get started')
        self.assertEqual(row['body'], text)
        self.assertTrue(row['url'].endswith('/doc/tutorial/start'))
        self.target = self.root / 'restricted'
        (self.root / 'site.xml').write_text('<meta name=robots content=nofollow><a href="/doc/tutorial/start.html">Go</a>')
        with self.assertRaisesRegex(ValueError, 'Hidden contents page'):
            self.convert(dict(site, reader='go'))

    def test_typescript_uses_public_permalink(self):
        text = 'Narrowing a union type allows TypeScript to refine a variable inside a conditional statement.'
        page = '---\ntitle: Narrowing\npermalink: /docs/handbook/2/narrowing.html\n---\n' + text
        site = self.archive({'packages/documentation/copy/en/handbook-v2/Narrowing.md': page}, [])
        (self.root / 'site.xml').write_text('<a href="/docs/handbook/2/narrowing.html">Types</a>')
        self.convert(dict(site, reader='typescript'))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['title'], 'Narrowing')
        self.assertTrue(row['url'].endswith('/docs/handbook/2/narrowing.html'))

    def test_archive_redirect_must_have_an_allowed_policy(self):
        (self.root / 'mirror.org.robots').write_text('User-agent: *\nDisallow: /*.zip$')
        (self.root / 'numpy.zip').write_bytes(b'archive')
        mirror = dict(status=200, url='https://mirror.org/robots.txt',
                      sha256=hashlib.sha256((self.root / 'mirror.org.robots').read_bytes()).hexdigest())
        archive = dict(url='https://numpy.org/numpy.zip', redirects=['https://mirror.org/numpy.zip'],
                       sha256=hashlib.sha256(b'archive').hexdigest())
        with self.assertRaises(ValueError):
            self.convert(**{'mirror.org.robots': mirror, 'numpy.zip': archive})
        self.assertFalse(self.target.exists())

    def test_gtk_checks_owning_type_and_published_c_identifier(self):
        note = 'Sets the visibility of a widget in this application, preserving its relationship to the window.'
        source = f"""<repository xmlns:c="http://www.gtk.org/introspection/c/1.0">
<namespace name="Gtk" version="4.0"><class name="Widget">
<method name="set_visible" c:identifier="gtk_widget_set_visible"><doc>{note}</doc></method>
<method name="hidden" c:identifier="gtk_widget_hidden"><doc>{note} Hidden.</doc></method>
<method name="old" c:identifier="gtk_widget_old"><doc>{note} Old.</doc></method>
<method name="wrong" c:identifier="gtk_widget_wrong"><doc>{note} Wrong.</doc></method>
</class></namespace></repository>"""
        site = self.archive({'Gtk-4.0.gir': source}, [])
        symbols = [dict(type='method', name=name, type_name='Widget', ident='gtk_widget_' + ident,
                        deprecated='4.6' if name == 'old' else None)
                   for name, ident in [('set_visible', 'set_visible'), ('wrong', 'different'), ('old', 'old')]]
        catalog = dict(meta={'ns': 'Gtk', 'version': '4.0', 'generator': 'gi-docgen'}, symbols=symbols)
        (self.root / 'site.xml').write_text(json.dumps(catalog))
        self.convert(dict(site, reader='gir', member='Gtk-4.0.gir'))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['url'], self.site['base'] + 'method.Widget.set_visible.html')
        self.assertEqual(row['body'], note)
        self.assertEqual(row['title'], 'Gtk.Widget.set_visible')

    def test_django_uses_published_directory_and_excludes_the_sidebars(self):
        text = 'このガイドではウェブアプリケーションでデータベースを利用する方法と、ビューから利用者にデータを表示する方法を例とともに説明します。' * 2
        page = f'<div id="yui-main"><section>{text}</section></div><div>Sidebar</div>'
        self.inventory({'intro/tutorial': 'チュートリアル', 'intro/untranslated': 'Guide'}, suffix='/')
        with ZipFile(self.root / 'numpy.zip', 'w') as archive:
            archive.writestr('intro/tutorial.html', page)
            archive.writestr('intro/untranslated.html', page.replace(text, '例 ' + 'Use the framework. ' * 10))
        self.convert(dict(self.site, reader='django', lang='ja', scope=['intro/']))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['url'], self.site['base'] + 'intro/tutorial/')
        self.assertEqual(row['body'], text)

    def test_python_reference_reads_literal_docstrings_without_importing_code(self):
        note = 'Return the average of the supplied numbers, with an option to ignore missing values in the sequence.'
        file = 'lib/example/_math.py'
        program = f'''raise RuntimeError("do not import")
def average(x):
    """{note}

    Examples
    --------
    >>> hidden()
    """
def hidden(x):
    """{note} Unpublished."""
'''
        site = self.archive({file: program, 'lib/example/__init__.py': 'from ._math import average',
                             'lib/example/tests/data.py': program}, [])
        self.inventory({'api/example.average': 'average', 'api/example.tests.data.average': 'test',
                        'api/example.missing': 'no source'})
        self.convert(dict(site, catalog='numpy.inv', reader='python', package='lib/example', scope=['api/']))
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['title'], 'example.average')
        self.assertEqual(row['body'], note)
        self.assertEqual(row['url'], self.site['base'] + 'api/example.average.html')
        self.assertEqual(json.loads((self.target / 'manifest.jsonl').read_text())['path'], file)

    def test_python_excludes_modules_with_separate_terms_and_private_members(self):
        note = 'Return a summary of the measurements, accounting for all included samples at their original weight.'
        program = f'''class Data:
    def _private(self):
        """{note} Private."""
    def summary(self):
        """{note}

        .. code-block:: python

            import example
        """
'''
        files = {'lib/example/core.py': program, 'lib/example/vendor_copy.py': program,
                 'lib/example/api/__init__.py': 'from ..core import Data as Result'}
        site = self.archive(files, [])
        self.inventory({'api/example.api.Result.summary': 'summary', 'api/example.api.Result._private': 'private',
                        'api/example.vendor_copy.Data.summary': 'excluded'})
        result = self.convert(dict(site, catalog='numpy.inv', reader='python', package='lib/example',
                                   scope=['api/'], exclude_modules=['lib/example/vendor_copy.py']))
        self.assertNotIn('duplicate_body', result['sources']['sample'])
        row = json.loads((self.target / 'pages.jsonl').read_text())
        self.assertEqual(row['title'], 'example.api.Result.summary')
        self.assertEqual(row['body'], note)

    def test_malformed_policy_rejects_all_direct_inputs(self):
        (self.root / 'numpy.org.robots').write_text('User-agent: *\nDisallow: wrong.example/relative')
        with self.assertRaises(ValueError):
            self.convert()
        self.assertFalse(self.target.exists())



if __name__ == '__main__':
    unittest.main()
