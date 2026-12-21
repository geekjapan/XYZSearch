"""Exercise the offline Python documentation converter through its CLI."""
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from zipfile import ZIP_DEFLATED, ZipFile

ROOT = 'python-3.15-docs-html/'
TUTORIAL = 'tutorial/index.html'


def page(lang, body, *, tag='main', meta='', release='3.15.3'):
    title = 'The Python Tutorial' if lang == 'en' else 'Python チュートリアル'
    suffix = 'documentation' if lang == 'en' else 'ドキュメント'
    return f'''<html lang="{lang}"><head>
      <link rel="canonical" href="https://docs.python.org/3/tutorial/index.html">
      <title>{title} &#8212; Python {release} {suffix}</title>{meta}
      </head><body>Before<{tag}>{body}</{tag.split()[0]}>After</body></html>'''


class PythonDocs(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.output = self.directory / 'articles.jsonl'
        self.en = {TUTORIAL: page('en', 'Learn Python')}
        self.ja = {TUTORIAL: page('ja', 'Python を学ぶ')}

    def convert(self, extra_ja=()):
        for lang, files in [('en', self.en), ('ja', self.ja)]:
            with ZipFile(self.directory / f'{lang}.zip', 'w', ZIP_DEFLATED) as archive:
                entries = list(files.items())
                if lang == 'ja':
                    entries.extend(extra_ja)
                for name, content in entries:
                    archive.writestr(ROOT + name, content)
        return subprocess.run(
            [sys.executable, Path(__file__).resolve().with_name('python_docs.py'),
             '--en', 'en.zip', '--ja', 'ja.zip', '--output', self.output.name],
            cwd=self.directory, capture_output=True, text=True)

    def test_localized_urls_and_visible_text_survive_english_canonical(self):
        self.en[TUTORIAL] = page('en', '''
            <h1>Learn<a class="headerlink">¶</a></h1><p>Python &amp; <b>more</b>.</p>
            <nav>menu</nav><div role="navigation"><i>related</i></div>
            <svg><title>Life Events</title></svg>
            <span style="display: none">invisible</span><span aria-hidden="true">icon</span>
            <script>alert(1)</script><style>body{}</style><span hidden>hidden</span>
            <div hidden><div role="main">private</div></div>''')
        self.ja[TUTORIAL] = page('ja', 'Python を<br>学ぶ', tag='div role="main"')
        result = self.convert()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, '')
        self.assertIn('en=1', result.stderr)
        self.assertIn('ja=1', result.stderr)
        lines = self.output.read_text(encoding='utf-8').splitlines()
        self.assertEqual([json.loads(line) for line in lines], [
            dict(url='https://docs.python.org/3/tutorial/index.html', lang='en',
                 title='The Python Tutorial — Python 3.15.3 documentation',
                 body='Learn Python & more.'),
            dict(url='https://docs.python.org/ja/3/tutorial/index.html', lang='ja',
                 title='Python チュートリアル — Python 3.15.3 ドキュメント',
                 body='Python を 学ぶ'),
        ])

    def assert_rejected(self, extra_ja=()):
        result = self.convert(extra_ja)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn('Traceback', result.stderr)
        self.assertEqual(sorted(p.name for p in self.directory.iterdir()), ['en.zip', 'ja.zip'])

    def test_bad_second_archive_never_publishes_partial_output(self):
        for article in (page('en', 'Wrong language'),
                        page('ja', '別バージョン', release='3.15.2'),
                        page('ja', 'ディレクトリと不一致', release='3.14.1'),
                        page('ja', '言語なし').replace('lang="ja"', ''),
                        page('ja', '途中で切れた')[:-16],
                        b'\xff'):
            with self.subTest(article=article):
                self.ja[TUTORIAL] = article
                self.assert_rejected()

    def test_only_indexable_manual_pages(self):
        for name in ('_static/demo.html', 'search.html', 'genindex-A.html',
                     'whatsnew/changelog.html', 'library/x.js', 'deprecations/index.html'):
            self.en[name] = page('en', 'junk')
        self.en['library/functions.html'] = '<html><meta http-equiv="refresh"></html>'
        self.en['library/old.html'] = page('en', 'redirect', meta='<meta HTTP-EQUIV="Refresh">')
        self.en['library/off.html'] = page('en', 'hidden',
                                           meta='<meta name="robots" content="follow, NOINDEX">')
        self.en['library/empty.html'] = page('en', '<nav>menu</nav>')
        self.ja['library/missing.html'] = page('ja', 'English text only<nav>メニュー</nav>')
        self.en['library/email.message.html'] = page('en', 'MIME')
        self.ja['glossary.html'] = page('ja', '用語集')
        result = self.convert()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertCountEqual(
            [json.loads(line)['url'] for line in self.output.read_text().splitlines()],
            ['https://docs.python.org/3/tutorial/index.html',
             'https://docs.python.org/3/library/email.message.html',
             'https://docs.python.org/ja/3/tutorial/index.html',
             'https://docs.python.org/ja/3/glossary.html'])

    def test_snippet_restrictions_apply_to_the_page_or_marked_subtree(self):
        for name, rule in [('none', 'none,foo'), ('hidden', 'NoSnippet'), ('zero', 'max-snippet:0'),
                           ('limit', 'max-snippet: 15'), ('archive', 'noarchive')]:
            self.en[f'library/{name}.html'] = page('en', name, meta=f'<meta name=robots content="{rule}">')
        self.en['library/agent.html'] = page(
            'en', 'restricted', meta='<meta name="XYZSearch" content="nosnippet"><meta name=robots content="all">')
        self.en[TUTORIAL] = page('en', 'Read <div data-nosnippet><b>restricted</b></div>this',
                                 meta='<meta name="anotherbot" content="nosnippet">')
        self.ja['library/secret.html'] = page('ja', '抜粋不可', tag='main data-nosnippet')
        result = self.convert()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([json.loads(line)['body'] for line in self.output.read_text().splitlines()],
                         ['Read this', 'Python を学ぶ'])

    def test_unsafe_zip_paths_are_rejected(self):
        for name in ('../library/x.html', 'library/../../x.html', 'library/%2e%2e/x.html',
                     'library/..\\x.html', '/library/x.html', 'library/x#y.html'):
            with self.subTest(name=name):
                self.ja[name] = page('ja', '不正')
                self.assert_rejected()
                del self.ja[name]

    def test_duplicate_pages_are_rejected(self):
        self.ja['library/x.html'] = '<html><meta http-equiv="refresh"></html>'
        with self.assertWarnsRegex(UserWarning, 'Duplicate name'):
            self.assert_rejected([('library/x.html', page('ja', '別内容'))])

    def test_missing_translated_tutorial_prevents_publication(self):
        self.ja['library/os.html'] = page('ja', 'ファイル操作')
        self.ja[TUTORIAL] = page('ja', 'Unavailable')
        self.assert_rejected()

    def test_oversize_article_is_rejected(self):
        self.en['library/oversize.html'] = page('en', 'x' * (2 * 1024 * 1024))
        self.assert_rejected()

    def test_oversize_archive_is_rejected_before_extraction(self):
        one_mib = b'x' * (1024 * 1024)
        self.ja.update({f'_static/{i}': one_mib for i in range(128)})
        self.assert_rejected()

    def test_existing_destination_is_unchanged(self):
        self.output.write_bytes(b'previous')
        result = self.convert()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.output.read_bytes(), b'previous')


if __name__ == '__main__':
    unittest.main()
