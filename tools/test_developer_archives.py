import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from zipfile import ZipFile, ZipInfo
import zlib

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
        (self.root / 'numpy.org.robots').write_text('User-agent: *\nDisallow: /doc/2.5/reference/blocked')
        (self.root / 'numpy.LICENSE').write_text('Redistribution terms\n')

    def convert(self, site=None, **files):
        pins = {p.name: dict(sha256=hashlib.sha256(p.read_bytes()).hexdigest())
                for p in self.root.iterdir() if p.is_file()}
        pins.update(files)
        return build(self.root, self.target, {'files': pins, 'sources': {'sample': site or self.site}})

    def inventory(self, pages):
        data = '\n'.join(f'{p} std:doc -1 {p}.html {title}' for p, title in pages.items())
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


if __name__ == '__main__':
    unittest.main()
