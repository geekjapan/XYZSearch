"""Check the offline converter with synthetic XML and publication files."""
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import dotnet_archives as dotnet
else:
    import dotnet_archives as dotnet


BASE = 'https://learn.microsoft.com/en-us/dotnet/api/'
VIEW = 'net-11.0'
SITEMAP = 'https://learn.microsoft.com/_sitemaps/dotnet_en-us_72.xml'
NAMESPACE = 'http://www.sitemaps.org/schemas/sitemap/0.9'
REVISION = '1' * 40
TEXT = ('Maintains a directory of available storage locations for use when the original '
        'copy of a document becomes inaccessible to the application.')
TYPE = 'T:Sample.Directory'
PATH = 'xml/Sample/Directory.xml'


class DotnetArchives(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / 'out'
        self.pinfile = self.root / 'sources.json'
        self.enterContext(patch.object(dotnet, 'PINS', self.pinfile))
        self.url = BASE + 'sample.directory?view=' + VIEW
        self.urls = [self.url]
        self.robots = 'User-agent: *\nDisallow: /private\n'
        self.summary = TEXT
        self.members = ''
        self.ids = []
        self.pax = REVISION
        self.extra_files = {}

    def prepare(self):
        members = ''.join(f'<Member Id="{mid}"/>' for mid in self.ids)
        xml = {
            'xml/_filter.xml': '<filter/>',
            'LICENSE': 'License',
            'ThirdPartyNotices': 'Notices',
            f'xml/FrameworksIndex/{VIEW}.xml': (
                f'<Framework Name="{VIEW}"><Namespace Name="Sample">'
                f'<Type Id="{TYPE}">{members}</Type></Namespace></Framework>'),
            PATH: (f'<Type FullName="Sample.Directory"><TypeSignature Language="DocId" Value="{TYPE}"/>'
                   f'<Docs><summary>{self.summary}</summary></Docs><Members>{self.members}</Members></Type>'),
        }
        xml.update(self.extra_files)
        archive = self.root / 'dotnet-api-docs.tgz'
        with tarfile.open(archive, 'w:gz', pax_headers={'comment': self.pax}) as out:
            for name, contents in xml.items():
                item = tarfile.TarInfo('dotnet-api-docs-main/' + name)
                data = contents.encode()
                item.size = len(data)
                out.addfile(item, BytesIO(data))
        urls = ''.join(f'<url><loc>{url}</loc></url>' for url in self.urls)
        files = {
            'ms-index': (f'<sitemapindex xmlns="{NAMESPACE}"><sitemap><loc>{SITEMAP}</loc>'
                         '</sitemap></sitemapindex>'),
            'ms-dotnet-72': f'<urlset xmlns="{NAMESPACE}">{urls}</urlset>',
            'learn.microsoft.com.robots': self.robots,
            'codeload.github.com.404': '404: Not Found',
        }
        for name, text in files.items():
            (self.root / name).write_text(text)
        checks = {name: sha256((self.root / name).read_bytes()).hexdigest()
                  for name in [archive.name, *files]}
        pins = dict(revision=REVISION, views=[VIEW], sitemaps={'ms-dotnet-72': SITEMAP},
                    sha256=checks, notices={k: sha256(xml[k].encode()).hexdigest()
                                           for k in ('LICENSE', 'ThirdPartyNotices')})
        self.pinfile.write_text(json.dumps(pins))

    def build(self):
        self.prepare()
        dotnet.build(self.root, self.root, self.out)
        return [json.loads(line) for line in (self.out / 'pages.jsonl').read_text().splitlines()]

    def test_attributed_page_uses_published_view_and_pinned_document(self):
        self.assertEqual(self.build(), [dict(url=self.url, title='Sample.Directory (.NET 11)',
                                            lang='en', body=TEXT)])
        entry = json.loads((self.out / 'manifest.jsonl').read_text())
        self.assertEqual(entry['url'], self.url)
        self.assertEqual(entry['path'], PATH)
        self.assertEqual(entry['doc_id'], TYPE)
        self.assertEqual(entry['revision'], REVISION)
        self.assertEqual(entry['body_sha256'], sha256(TEXT.encode()).hexdigest())
        self.assertEqual(entry['license'], 'CC-BY-4.0')
        self.assertEqual((self.out / 'ThirdPartyNotices').read_text(), 'Notices')
        report = json.loads((self.out / 'report.json').read_text())
        for name in ('pages', 'manifest'):
            data = (self.out / (name + '.jsonl')).read_bytes()
            self.assertEqual(report[name + '_sha256'], sha256(data).hexdigest())

    def member(self, name, key, summary, extra=''):
        self.ids.append(key)
        self.members += (f'<Member MemberName="{name}"><MemberSignature Language="DocId" Value="{key}"/>'
                         f'<Docs><summary>{summary}</summary>{extra}</Docs></Member>')

    def test_one_documented_overload_for_the_exact_framework(self):
        self.urls = [BASE + 'sample.directory.lookup?view=' + VIEW,
                     BASE + 'sample.directory.-ctor?view=' + VIEW]
        lookup = 'M:Sample.Directory.Lookup``1(``0)'
        self.member('Lookup', 'M:Sample.Directory.Lookup', 'Checks a path.')
        self.member('Lookup&lt;T&gt;', lookup, TEXT)
        self.member('.ctor', 'M:Sample.Directory.#ctor', 'Opens the specified location and reads its '
                    'contents into a new collection of documents ordered by their last modification time.')
        self.member('Lookup', 'M:Sample.Directory.Lookup(System.String)',
                    'Reads a temporary copy of the directory and checks the contents of each document '
                    'against every registered expression before returning the matching file names to the caller.')
        self.ids.pop()
        rows = self.build()
        self.assertEqual({p['url'] for p in rows}, set(self.urls))
        self.assertEqual(next(p['body'] for p in rows if p['url'] == self.urls[0]), TEXT)
        entries = map(json.loads, (self.out / 'manifest.jsonl').read_text().splitlines())
        self.assertEqual({e['doc_id'] for e in entries}, {lookup, 'M:Sample.Directory.#ctor'})

    def test_keeps_readable_mentions_and_remarks_but_no_examples_or_code(self):
        self.urls = [BASE + 'sample.directory.open?view=' + VIEW]
        self.member('Open', 'M:Sample.Directory.Open',
                    'Locates the <see cref="T:Sample.Record"/> that holds the requested document.',
                    f"""<remarks><format type="text/markdown"><![CDATA[
## Remarks
The <xref:Sample.Record> can be loaded into memory. {TEXT}

## Examples
:::code language="csharp" source="example.cs":::
Secret example.
]]></format></remarks><example>Another example.</example><code>private void Entry();</code>""")
        rows = self.build()
        self.assertEqual([p['body'] for p in rows], [
            'Locates the Record that holds the requested document. The Record can be loaded into memory. ' + TEXT])

    def test_generated_names_code_and_boilerplate_cannot_fill_the_prose_minimum(self):
        cases = [
            ('Long', f'Identifies a <see cref="T:Sample.{"Widget" * 16}"/>.'),
            ('Code', 'Only a short summary.<code>' + TEXT + '</code>'),
            ('Template', 'Gets or sets a value indicating whether a document is available. ' * 4),
            ('Reserved', 'This type is for internal use only. Applications should perform all document '
                         'updates through the session associated with the current directory.'),
            ('Fenced', 'Finds a path.\n\n```cs\n' + TEXT + '\n```'),
        ]
        for name, summary in cases:
            self.member(name, 'M:Sample.Directory.' + name, summary)
            self.urls.append(BASE + 'sample.directory.' + name.lower() + '?view=' + VIEW)
        self.assertEqual([p['url'] for p in self.build()], [self.url])

    def test_keep_one_copy_of_the_same_or_nearly_identical_explanation(self):
        for name, summary in [('Copy', TEXT), ('Variation', TEXT.replace('directory', 'list'))]:
            self.urls.append(BASE + 'sample.directory.' + name.lower() + '?view=' + VIEW)
            self.member(name, 'M:Sample.Directory.' + name, summary)
        self.assertEqual([p['url'] for p in self.build()], [self.url])

    def test_publication_needs_exact_unique_view_path_locale_and_robots_permission(self):
        self.robots = 'User-agent: *\nDisallow: /en-us/dotnet/api/sample.directory.private?view=*\n'
        for name, url in {
            'Private': 'sample.directory.private?view=net-11.0',
            'Unversioned': 'sample.directory.unversioned',
            'Old': 'sample.directory.old?view=net-10.0',
            'Redirect': 'sample.directory.redirect?view=net-11.0&amp;redirect=1',
            'Locale': 'sample.directory.locale?view=net-11.0',
            'Ambiguous': 'sample.directory.ambiguous?view=net-11.0',
        }.items():
            prefix = BASE.replace('/en-us/', '/de-de/') if name == 'Locale' else BASE
            with self.subTest(name=name):
                self.out = self.root / name
                self.members, self.ids = '', []
                self.urls = [self.url, prefix + url]
                if name == 'Ambiguous':
                    self.urls.append(BASE + 'sample.directory.ambiguous?view=net-10.0')
                self.member(name, 'M:Sample.Directory.' + name, 'When the user changes the current window, '
                            'the compositor must redraw all visible layers before it handles other events.')
                self.assertEqual([p['url'] for p in self.build()], [self.url])

    def test_refuse_untrusted_paths_and_active_xml(self):
        self.extra_files = {'../escaped': 'not a document'}
        with self.assertRaises(ValueError):
            self.build()
        self.extra_files = {'xml/Sample/Unsafe.xml': '<!DOCTYPE Type [<!ENTITY text "extra">]>'
                            '<Type FullName="Sample.Unsafe"><Docs><summary>&text;</summary></Docs></Type>'}
        with self.assertRaises(ValueError):
            self.build()
        self.assertFalse(self.out.exists())

    def test_pin_revision_and_policy_failures_leave_no_candidate(self):
        self.prepare()
        for name in ('ms-index', 'ms-dotnet-72', 'learn.microsoft.com.robots',
                     'codeload.github.com.404', 'dotnet-api-docs.tgz'):
            with self.subTest(name=name):
                path = self.root / name
                original = path.read_bytes()
                path.write_bytes(original + b'X')
                with self.assertRaises(ValueError):
                    dotnet.build(self.root, self.root, self.out)
                path.write_bytes(original)
                self.assertFalse(self.out.exists())
        self.pax = '2' * 40
        with self.assertRaises(ValueError):
            self.build()
        self.pax = REVISION
        self.robots = 'User-agent: *\nDisallow: /_sitemaps/\n'
        with self.assertRaises(ValueError):
            self.build()
        self.assertFalse(self.out.exists())

    def test_repeated_builds_produce_identical_bytes_without_overwriting(self):
        self.build()
        with self.assertRaises(FileExistsError):
            dotnet.build(self.root, self.root, self.out)
        other = self.root / 'second'
        dotnet.build(self.root, self.root, other)
        self.assertEqual({p.name: p.read_bytes() for p in self.out.iterdir()},
                         {p.name: p.read_bytes() for p in other.iterdir()})

    def test_documented_parameters_and_paragraphs_keep_their_meaning(self):
        self.urls = [BASE + 'sample.directory.seek?view=' + VIEW]
        self.member('Seek', 'M:Sample.Directory.Seek(System.Int32)', 'Selects a destination.',
                    '<param name="offset">The distance between the start of the file and the selected '
                    'position.</param><remarks><para>The <see cref="P:Sample.List`1.Count"/> property '
                    'indicates the [number](https://example.invalid/) of available positions.</para></remarks>')
        body = self.build()[0]['body']
        self.assertIn('offset', body)
        self.assertIn('The distance between the start of the file', body)
        self.assertIn('The Count property indicates the number of available positions.', body)
        self.assertNotIn('example.invalid', body)

    def test_frequent_phrases_do_not_count_as_topic_specific_prose(self):
        for name in ('Apple', 'Berry', 'Carrot', 'Date', 'Egg', 'Fig'):
            self.urls.append(BASE + 'sample.directory.' + name.lower() + '?view=' + VIEW)
            self.member(name, 'M:Sample.Directory.' + name, f'Looks up {name} in this collection. '
                        'The operation always succeeds when the application has been registered with '
                        'the administrator of the current environment and the active session is valid.')
        self.assertEqual([p['url'] for p in self.build()], [self.url])

    def test_drop_inline_code_and_unavailable_examples_and_space_adjacent_names(self):
        self.urls = [BASE + 'sample.directory.locate?view=' + VIEW]
        self.member('Locate', 'M:Sample.Directory.Locate',
                    'Loads the <see cref="T:Sample.Preview"/>from the selected directory. ' + TEXT,
                    """<remarks>
                    <para>Check the highlight with marker.Run("code"); before proceeding.</para>
                    <para>The following table shows all supported preview formats.</para>
                    </remarks>""")
        self.assertEqual(self.build()[0]['body'], 'Loads the Preview from the selected directory. ' + TEXT)

    def test_sitemap_membership_does_not_override_hidden_overloads(self):
        self.urls.append(BASE + 'sample.directory.lookup?view=' + VIEW)
        self.member('Lookup', 'M:Sample.Directory.Lookup', 'Searches a temporary copy of the selected '
                    'directory for all the documents that match the supplied expression and file type.')
        self.members = self.members.replace('<Docs>', '<Attributes><Attribute><AttributeName>'
                                            '[Hidden(Never)]</AttributeName></Attribute></Attributes><Docs>')
        self.extra_files['xml/_filter.xml'] = (
            '<filter><apiFilter apply="true"><namespaceFilter name="Sample"><typeFilter name="*">'
            '<memberFilter name="*"><attributeFilter name="Hidden(Never)" expose="false"/>'
            '</memberFilter></typeFilter></namespaceFilter></apiFilter></filter>')
        self.assertEqual([p['url'] for p in self.build()], [self.url])

    def test_refuse_ambiguous_members_that_differ_only_in_case(self):
        self.urls.append(BASE + 'sample.directory.lookup?view=' + VIEW)
        for name in ('Lookup', 'LookUp'):
            self.member(name, 'M:Sample.Directory.' + name,
                        'Searches a temporary copy of the selected directory for all the documents '
                        'that match the supplied expression and file type.')
        self.assertEqual([p['url'] for p in self.build()], [self.url])


if __name__ == '__main__':
    unittest.main()
