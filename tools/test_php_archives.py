"""Exercise the offline PHP builder with small, self-contained DocBook archives."""
import hashlib
from io import BytesIO
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import php_archives as php
else:
    import php_archives as php


EN = ('Each item is converted to a string before the comparison. '
      'The original array keeps its keys and values.')
JA = ('比較を始める前に、配列の各要素を文字列に変換します。元の配列のキーと値は変更されません。'
      '比較には指定した関数を使います。関数に渡される引数の順序は、配列の要素の順序と同じです。')
EXT = ('The driver connects to the server when the first command runs. '
       'An existing connection can serve subsequent commands.')


def chapter(identifier, content):
    return f'<chapter xmlns="http://docbook.org/ns/docbook" xml:id="{identifier}">{content}</chapter>'


def records(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


class PhpArchives(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / 'out'
        self.policy = self.root / 'www.php.net.robots'
        self.policy.write_text('User-agent: *\nDisallow: /private/\n')
        (self.root / 'codeload.github.com.robots.404').write_text('404: Not Found')
        self.files = {
            'en': {'reference/array.xml': chapter('arrays', f'<para>{EN}</para>')},
            'ja': {'reference/array.xml': '<!-- Status: ready -->' + chapter('arrays', f'<para>{JA}</para>')},
            'extensions': {'reference/driver.xml': chapter('db', f'<simpara>{EXT}</simpara>')},
        }
        self.index = {
            'en': [dict(id='arrays', name='Arrays'), dict(id='db', name='Driver', manual='extensions')],
            'ja': [dict(id='arrays', name='配列'), dict(id='db', name='Driver', manual='extensions')],
        }

    def snapshot(self):
        for lang, rows in self.index.items():
            (self.root / f'{lang}.json').write_text(json.dumps(rows))
        for edition, files in self.files.items():
            with tarfile.open(self.root / f'{edition}.tar.gz', 'w:gz') as archive:
                for name, text in files.items():
                    item = tarfile.TarInfo(f'doc-{edition}-{php.REVISIONS[edition]}/{name}')
                    item.size = len(text.encode())
                    archive.addfile(item, BytesIO(text.encode()))
        pins = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in self.root.iterdir()}
        mock = patch.dict(php.INPUTS, pins)
        mock.start()
        self.addCleanup(mock.stop)

    def test_reject_tampered_inputs_without_leaving_a_candidate(self):
        self.snapshot()
        for filename in ('en.json', 'ja.tar.gz', 'www.php.net.robots', 'codeload.github.com.robots.404'):
            path = self.root / filename
            original = path.read_bytes()
            with self.subTest(filename=filename):
                destination = self.root / (filename + '.out')
                path.write_bytes(original + b' ')
                with self.assertRaises(ValueError):
                    php.build(self.root, destination)
                self.assertFalse(destination.exists())
            path.write_bytes(original)

    def test_publication_requires_the_exact_edition_and_allowed_url(self):
        self.policy.write_text('User-agent: *\nDisallow: /manual/en/*private.php$\n')
        self.index['en'].extend([
            dict(id='arrays', name='Other name'),
            dict(id='private', name='Private'),
            dict(id='escape/../path', name='Invalid'),
            dict(id='missing', name='Missing'),
        ])
        self.files['en']['reference/array.xml'] = chapter(
            'arrays', f'<para>{EN}</para>' + chapter('private', f'<para>{EXT}</para>'))
        self.files['en']['reference/unknown.xml'] = chapter('unknown', f'<para>{JA}</para>')
        self.files['en']['reference/escape.xml'] = chapter('escape/../path', f'<para>{JA}</para>')
        self.snapshot()
        report = php.build(self.root, self.out)
        pages = records(self.out / 'pages.jsonl')
        self.assertEqual([row['body'] for row in pages], [EN, JA, EXT])
        self.assertEqual([row['lang'] for row in pages], ['en', 'ja', 'en'])
        self.assertEqual(report['sources']['en']['policy_denied'], 1)
        self.assertEqual(report['sources']['en']['invalid_index_entry'], 1)
        self.assertEqual(report['sources']['en']['missing_source'], 1)

    def test_unverified_or_disallowed_index_stops_the_build(self):
        self.snapshot()
        for text in ('<html>Not a policy</html>', 'User-agent: *\nDisallow: /js/search-index.php?lang=ja$'):
            with self.subTest(text=text):
                self.policy.write_text(text)
                php.INPUTS[self.policy.name] = hashlib.sha256(text.encode()).hexdigest()
                with self.assertRaises(ValueError):
                    php.build(self.root, self.out)
                self.assertFalse(self.out.exists())

    def test_docbook_keeps_parameter_context_and_omits_code_and_unresolved_prose(self):
        self.files['en']['reference/array.xml'] = chapter('arrays', f'''
            <refnamediv><refpurpose>Compare array entries</refpurpose></refnamediv>
            <refsect1 role="description">
              &reftitle.description;
              <para>Returns &false; when <parameter>values</parameter> is empty.</para>
              <para>Unknown &unresolved; fragment.</para>
              <para><example><para>Not an instruction</para>
                <programlisting><![CDATA[<?php echo 42; ?>]]></programlisting></example></para>
              <para><variablelist><varlistentry>
                <term><parameter>values</parameter></term>
                <listitem><para>{EN}</para></listitem>
              </varlistentry></variablelist></para>
            </refsect1>
            <refsect1 role="seealso"><para>Unrelated links</para></refsect1>
        ''')
        self.snapshot()
        php.build(self.root, self.out)
        page = records(self.out / 'pages.jsonl')[0]
        self.assertEqual(page['body'], 'Compare array entries\nReturns false when values is empty.\n[values] ' + EN)

    def test_invalid_stubs_and_code_cannot_fill_the_prose_threshold(self):
        extra = {
            'blank': '<para>Short.</para><programlisting>' + EN + '</programlisting>',
            'repeat': '<para>Short answer.</para>' * 10,
            'unclear': '&warn.undocumented.func;<para>' + EN + '</para>',
            'hidden': '<para role="comment">' + EN + '</para>',
            'noindex': '<para role="noindex">' + EN + '</para>',
            'only-purpose': '<refpurpose>' + EN + '</refpurpose>',
            'draft': '<para>' + EN + '</para>',
            'removed': '&warn.deprecated.function-7-1-0.removed-7-2-0;<para>' + EN + '</para>',
            'placeholder': '<para>FIXME ' + EN + '</para>',
            'escaped': '<para>&lt;script&gt;' + EN + '&lt;/script&gt;</para>',
            'external': '<para>&other;</para>',
        }
        for slug, contents in extra.items():
            self.index['en'].append(dict(id=slug, name=slug))
            xml = chapter(slug, contents.replace('Each item', 'Another item'))
            if slug == 'external':
                xml = '<!DOCTYPE chapter [<!ENTITY other SYSTEM "file:///absent">]>' + xml
            if slug == 'draft':
                xml = xml.replace('<chapter ', '<chapter status="draft" ')
            self.files['en'][f'reference/{slug}.xml'] = xml
        self.snapshot()
        php.build(self.root, self.out)
        self.assertEqual([page['body'] for page in records(self.out / 'pages.jsonl')], [EN, JA, EXT])

    def test_only_technical_sources_and_real_prose_count(self):
        self.index['en'].extend([dict(id='history', name='History'), dict(id='long-label', name='Short'),
                                 dict(id='symbols', name='Symbol list')])
        self.files['en']['appendices/history.xml'] = chapter('history', f'<para>Background {EN}</para>')
        self.files['en']['reference/symbols.xml'] = chapter('symbols', '''
            <para>List of classes defined here.</para><para>EXCEPTION_CLASS_NAME_MORE_THAN_THIRTY_LETTERS</para>
            <para>ANOTHER_EXCEPTION_CLASS_NAME_MORE_THAN_THIRTY_LETTERS</para>
        ''')
        self.files['en']['reference/label.xml'] = chapter('long-label', f'''
            <varlistentry><term>{'X' * 72}</term><listitem><para>Too short.</para></listitem></varlistentry>
        ''')
        self.snapshot()
        php.build(self.root, self.out)
        self.assertEqual([page['body'] for page in records(self.out / 'pages.jsonl')], [EN, JA, EXT])

    def test_drop_ambiguous_urls_duplicate_body_and_untranslated_text(self):
        self.index['en'].extend([dict(id='twice', name='Ambiguous'), dict(id='copy', name='Duplicate')])
        self.index['ja'].append(dict(id='fallback', name='Fallback'))
        for name in ('one', 'two'):
            self.files['en'][f'reference/{name}.xml'] = chapter('twice', f'<para>{name} {EN}</para>')
        self.files['en']['reference/copy.xml'] = chapter('copy', f'<para>{EN.upper()}</para>')
        self.files['ja']['reference/fallback.xml'] = '<!-- Status: ready -->' + chapter(
            'fallback', f'<para>Untranslated. {EXT}</para>')
        self.snapshot()
        report = php.build(self.root, self.out)
        self.assertEqual([row['body'] for row in records(self.out / 'pages.jsonl')], [EN, JA, EXT])
        self.assertEqual(report['sources']['en']['ambiguous_source'], 1)
        self.assertEqual(report['sources']['en']['duplicate_body'], 1)
        self.assertEqual(report['sources']['ja']['language_mismatch'], 1)

    def test_prefer_indexed_primary_name_and_count_each_description_once(self):
        self.index['en'].append(dict(id='arrays', name='Collection::compare'))
        self.files['en']['reference/array.xml'] = chapter('arrays', f'''
            <refnamediv><refname>Collection::compare</refname><refpurpose>Each item is converted</refpurpose></refnamediv>
            <para>{EN}</para>
            <para>As in this example:</para>
        ''')
        self.snapshot()
        php.build(self.root, self.out)
        page = records(self.out / 'pages.jsonl')[0]
        self.assertEqual(page['title'], 'Collection::compare')
        self.assertEqual(page['body'], EN)

    def test_separate_manuals_with_one_english_extension_and_matching_credits(self):
        self.snapshot()
        php.build(self.root, self.out)
        pages = records(self.out / 'pages.jsonl')
        self.assertEqual(pages, [
            dict(url='https://www.php.net/manual/en/arrays.php', lang='en', title='Arrays', body=EN),
            dict(url='https://www.php.net/manual/ja/arrays.php', lang='ja', title='配列', body=JA),
            dict(url='https://www.php.net/manual/extensions/db.php', lang='en', title='Driver', body=EXT),
        ])
        entries = records(self.out / 'manifest.jsonl')
        for row, credit in zip(pages, entries, strict=True):
            self.assertEqual(credit['url'], row['url'])
            self.assertEqual(credit['body_sha256'], hashlib.sha256(row['body'].encode()).hexdigest())
            self.assertIn('PHP Documentation Group', credit['credit'])
            self.assertEqual(credit['license'], 'CC-BY-3.0')
        self.assertEqual(entries[1]['path'], 'reference/array.xml')
        self.assertEqual(entries[2]['source'], 'php/doc-extensions')
        report = json.loads((self.out / 'report.json').read_text())
        self.assertEqual(report['urls'], 3)
        for name in ('pages', 'manifest'):
            digest = hashlib.sha256((self.out / f'{name}.jsonl').read_bytes()).hexdigest()
            self.assertEqual(report[name + '_sha256'], digest)

    def test_repeating_the_build_preserves_the_original_and_reproduces_its_bytes(self):
        self.snapshot()
        php.build(self.root, self.out)
        other = self.root / 'other'
        with self.assertRaises(FileExistsError):
            php.build(self.root, self.out)
        php.build(self.root, other)
        for filename in ('pages.jsonl', 'manifest.jsonl', 'report.json'):
            self.assertEqual((self.out / filename).read_bytes(), (other / filename).read_bytes())


if __name__ == '__main__':
    unittest.main()
