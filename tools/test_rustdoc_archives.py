"""Exercise the offline builder with a small, local registry and rustdoc ZIP."""
import hashlib
import json
from io import BytesIO
from pathlib import Path
import tarfile
import tempfile
import unittest
import zipfile

if __package__:
    from . import rustdoc_archives
else:
    import rustdoc_archives


TEXT = ('Reading a channel waits until another task sends a message. '
        'When every sender is dropped, the receiver drains any remaining messages '
        'before reporting that the channel is closed.')
LICENSE = (b'Copyright Example Authors\nPermission is hereby granted, free of charge, '
           b'to any person obtaining a copy ... rights in the Software. '
           b'The above copyright notice and this permission notice ... '
           b'THE SOFTWARE IS PROVIDED "AS IS" ... IN NO EVENT SHALL ...')
MEMBER = 'async_lib/channel/fn.receive.html'
SOURCE = 'src/async_lib/channel.rs.html'
URL = 'https://docs.rs/async-lib/1.2.3/' + MEMBER


def document(body, extra='', *, name='receive', details='', kind='fn'):
    heading = {'fn': 'Function', 'struct': 'Struct'}[kind]
    return f"""<!DOCTYPE html><html lang="en"><head>
        <meta name="generator" content="rustdoc">
        <meta name="rustdoc-vars" data-current-crate="async_lib" data-root-path="../../">
        <title>{name} in async_lib::channel - Rust</title>{extra}</head>
        <body><main><section id="main-content"><div class="main-heading">
        <h1>{heading} <span class="{kind}">{name}</span></h1>
        <span class="sub-heading"><a class="src" href="../../{SOURCE}#1-2">Source</a></span></div>
        <pre class="rust item-decl"><code>pub fn receive()</code></pre>
        <details class="toggle top-doc" open><div class="docblock">{body}</div></details>
        {details}</section></main></body></html>"""


class RustdocArchives(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / 'out'
        self.registry = self.root / 'registry'
        self.registry.mkdir()
        self.zip = self.root / 'async-lib-1.2.3.zip'
        self.crate = self.root / 'async-lib-1.2.3.crate'
        self.index = self.registry / 'async-lib.index'
        self.robots = self.root / 'docs.rs.robots'
        self.robots.write_text('User-agent: *\nDisallow: /releases\n')
        self.files = {'Cargo.toml': b'[package]\nname="async-lib"\nversion="1.2.3"\nlicense="MIT OR Apache-2.0"\n',
                      'src/channel.rs': b'// private source\n', 'LICENSE-MIT': LICENSE,
                      'NOTICE': b'Project notice\n'}
        self.pages = {MEMBER: document(f'<p>{TEXT}</p>'), SOURCE: '<pre>private source</pre>'}

    def prepare(self):
        def sha(path):
            return hashlib.sha256(path.read_bytes()).hexdigest()

        with tarfile.open(self.crate, 'w:gz') as package:
            for name, content in self.files.items():
                item = tarfile.TarInfo('async-lib-1.2.3/' + name)
                item.size = len(content)
                package.addfile(item, BytesIO(content))
        with zipfile.ZipFile(self.zip, 'w') as docs:
            for name, content in self.pages.items():
                docs.writestr(name, content)
        self.index.write_text(json.dumps(dict(name='async-lib', vers='1.2.3', yanked=False,
                                              cksum=sha(self.crate))) + '\n')
        self.pin = dict(version='1.2.3', license='MIT', credit='Example Authors',
                        index_sha256=sha(self.index), zip_sha256=sha(self.zip), crate_sha256=sha(self.crate))
        self.pins = dict(docs_rs_robots_sha256=sha(self.robots), crates={'async-lib': self.pin})

    def build(self):
        pins = self.root / 'pins.json'
        pins.write_text(json.dumps(self.pins))
        return rustdoc_archives.build(self.root, self.registry, self.out, pins=pins)

    def test_publish_one_versioned_page_with_matching_attribution_and_notices(self):
        self.prepare()
        self.build()
        row = json.loads((self.out / 'pages.jsonl').read_text())
        self.assertEqual(row, dict(url=URL, lang='en', title='receive in async_lib::channel - Rust', body=TEXT))
        entry = json.loads((self.out / 'manifest.jsonl').read_text())
        self.assertEqual(entry['url'], URL)
        self.assertEqual(entry['path'], MEMBER)
        self.assertEqual(entry['body_sha256'], hashlib.sha256(TEXT.encode()).hexdigest())
        self.assertEqual(entry['license'], 'MIT')
        self.assertEqual(entry['credit'], 'Example Authors')
        licenses = self.out / 'licenses/async-lib-1.2.3'
        self.assertEqual((licenses / 'LICENSE-MIT').read_bytes(), LICENSE)
        self.assertEqual((licenses / 'NOTICE').read_bytes(), b'Project notice\n')
        report = json.loads((self.out / 'report.json').read_text())
        for which in ('pages', 'manifest'):
            data = (self.out / f'{which}.jsonl').read_bytes()
            self.assertEqual(report[f'{which}_sha256'], hashlib.sha256(data).hexdigest())

    def test_pinned_inputs_and_unyanked_registry_record_are_required_before_publication(self):
        for attr in ('crate', 'zip', 'robots', 'index'):
            with self.subTest(tampered=attr):
                self.prepare()
                self.out = self.root / attr
                path = getattr(self, attr)
                path.write_bytes(path.read_bytes() + b'x')
                with self.assertRaises(ValueError):
                    self.build()
                self.assertFalse(self.out.exists())
                if attr == 'robots':
                    path.write_bytes(path.read_bytes()[:-1])
        for change in (dict(cksum='0' * 64), dict(yanked=True), dict(name='other'), dict(vers='1.0.0')):
            with self.subTest(registry=change):
                self.prepare()
                self.out = self.root / next(iter(change))
                row = json.loads(self.index.read_text())
                self.index.write_text(json.dumps({**row, **change}))
                self.pin['index_sha256'] = hashlib.sha256(self.index.read_bytes()).hexdigest()
                with self.assertRaises(ValueError):
                    self.build()
                self.assertFalse(self.out.exists())

    def test_verify_package_identity_and_license_text_even_with_valid_digests(self):
        original = self.files.copy()
        cargo = original['Cargo.toml']
        for label, changes in [('wrong_name', {'Cargo.toml': cargo.replace(b'async-lib', b'other')}),
                               ('wrong_version', {'Cargo.toml': cargo.replace(b'1.2.3', b'0.0.1')}),
                               ('unsupported', {'Cargo.toml': cargo.replace(b'MIT OR Apache-2.0', b'GPL-3.0')}),
                               ('empty_license', {'LICENSE-MIT': b'License not included'}),
                               ('truncated_license', {'LICENSE-MIT': LICENSE.partition(b'IN NO EVENT')[0]}),
                               ('path', {'../LICENSE': LICENSE})]:
            with self.subTest(label=label):
                self.out = self.root / label
                self.files = original | changes
                self.prepare()
                with self.assertRaises(ValueError):
                    self.build()
                self.assertFalse(self.out.exists())

    def test_policy_applies_to_the_download_the_page_and_limitations_in_html(self):
        for n, rules in enumerate(['<html>blocked</html>', 'User-agent: *\nDisallow: /crate/async-lib/']):
            with self.subTest(policy=rules):
                self.out = self.root / f'policy{n}'
                self.robots.write_text(rules)
                self.prepare()
                with self.assertRaises(ValueError):
                    self.build()
                self.assertFalse(self.out.exists())
        self.robots.write_text('User-agent: XYZSearch\nDisallow: /*/fn.receive.html$')
        self.prepare()
        self.assertEqual(self.build()['urls'], 0)
        self.robots.write_text('User-agent: *\n')
        for n, tag in enumerate(['<meta name="robots" content="noindex,follow">',
                                 '<meta content="none" name="XYZSearch">',
                                 '<META NAME=Robots CONTENT="noSnippet">',
                                 '<meta name=robots content="max-snippet:23">',
                                 '<meta http-equiv=Refresh content="0;URL=other">']):
            with self.subTest(meta=tag):
                self.out = self.root / f'meta{n}'
                self.pages[MEMBER] = document(TEXT, tag)
                self.prepare()
                self.assertEqual(self.build()['urls'], 0)

    def test_require_the_default_target_matching_title_and_local_source_in_both_archives(self):
        doc = document(TEXT)
        self.pages.update({'x86_64-unknown-linux-gnu/' + MEMBER: doc,
                           'async_lib/all.html': doc, 'async_lib/other/fn.receive.html': doc,
                           'async_lib/channel/fn.send.html': doc, 'other/channel/fn.receive.html': doc})
        self.prepare()
        self.assertEqual(self.build()['urls'], 1)
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['url'], URL)
        for label, contents in [('lang', doc.replace('lang="en"', 'lang="fr"')),
                                ('generator', doc.replace('content="rustdoc"', 'content="other"')),
                                ('root', doc.replace('data-root-path="../../"', 'data-root-path="../"')),
                                ('library', doc.replace('data-current-crate="async_lib"', 'data-current-crate="other"')),
                                ('external', doc.replace('../../src/', 'https://docs.rs/other/src/')),
                                ('foreign', doc.replace('src/async_lib/', 'src/other/')),
                                ('unpublished', doc.replace('channel.rs.html', 'absent.rs.html'))]:
            with self.subTest(reason=label):
                self.out = self.root / label
                self.pages = {MEMBER: contents, SOURCE: 'module'}
                self.prepare()
                self.assertEqual(self.build()['urls'], 0)
        self.out = self.root / 'missing_source'
        self.pages = {MEMBER: doc, SOURCE: 'module'}
        del self.files['src/channel.rs']
        self.prepare()
        self.assertEqual(self.build()['urls'], 0)

    def test_reject_unsafe_or_ambiguous_members_and_skip_oversized_html(self):
        link = zipfile.ZipInfo('async_lib/linked.html')
        link.external_attr = 0o120777 << 16
        for n, path in enumerate(['../other', '/absolute', 'async_lib/../index.html', 'C:/other', link]):
            with self.subTest(path=path):
                self.out = self.root / f'invalid{n}'
                self.pages = {MEMBER: document(TEXT), SOURCE: 'module', path: 'other'}
                self.prepare()
                with self.assertRaises(ValueError):
                    self.build()
                self.assertFalse(self.out.exists())
        self.out = self.root / 'duplicate'
        self.pages = {MEMBER: document(TEXT), SOURCE: 'module'}
        self.prepare()
        with zipfile.ZipFile(self.zip, 'a') as docs, self.assertWarns(UserWarning):
            docs.writestr(MEMBER, document(TEXT))
        self.pin['zip_sha256'] = hashlib.sha256(self.zip.read_bytes()).hexdigest()
        with self.assertRaises(ValueError):
            self.build()
        self.out = self.root / 'oversize'
        self.pages[MEMBER] = document(TEXT + ' ' * (2 << 20))
        self.prepare()
        self.assertEqual(self.build()['urls'], 0)

    def test_keep_only_the_authors_prose_and_inline_names(self):
        body = ('<p>Reading a <code>channel</code> waits until another task sends a message.</p>'
                '<h2 id="examples"><a class="doc-anchor">§</a>Examples</h2>'
                '<div class="example-wrap"><pre><code>example();</code></pre><a>Run</a></div>'
                '<script>example();</script><style>pre {}</style><span hidden>hidden</span>'
                '<div class="warning"><p>When every sender is dropped, the receiver drains any remaining '
                'messages before reporting that the channel is closed.</p></div>')
        for n, section in enumerate(['trait-implementations', 'synthetic-implementations',
                                     'blanket-implementations', 'deref-methods-1', 'implementors']):
            with self.subTest(section=section):
                self.out = self.root / f'section{n}'
                rest = (f'<h2 id="{section}" class="section-header">Other</h2>'
                        '<div class="docblock">This trait comes from another library.</div>')
                self.pages[MEMBER] = document(body, details=rest)
                self.prepare()
                self.build()
                self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['body'], TEXT)

    def test_snippet_restrictions_on_ancestors_apply_to_the_main_description(self):
        for tag in ('html', 'body', 'main'):
            with self.subTest(tag=tag):
                self.out = self.root / tag
                self.pages[MEMBER] = document(TEXT).replace(f'<{tag}', f'<{tag} DATA-NOSNIPPET')
                self.prepare()
                self.assertEqual(self.build()['urls'], 0)

    def test_omit_scraped_examples_hidden_text_and_external_implementations(self):
        private = ('<span data-nosnippet>do not show</span>'
                   '<div aria-hidden="true">hidden</div><span style="display: none">hidden</span>')
        examples = ('<div class="docblock scraped-example-list">examples/source.rs:20</div>'
                    '<details class="toggle non-exhaustive"><div class="docblock">Generic</div></details>')
        self.pages[MEMBER] = document(TEXT + private, details=examples)
        self.prepare()
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['body'], TEXT)
        self.out = self.root / 'foreign_impl'
        external = ('<h2 id="implementations" class="section-header">Methods</h2>'
                    '<a class="src rightside" href="https://docs.rs/other/src/other/a.rs.html#2">Source</a>'
                    '<div class="docblock">external content</div>')
        self.pages[MEMBER] = document(TEXT, details=external)
        self.prepare()
        self.assertEqual(self.build()['urls'], 0)

    def test_exclude_short_stubs_repeated_templates_and_normalized_aliases(self):
        for name in ('Alpha', 'Beta', 'Gamma', 'Delta'):
            body = f'{name} is a wrapper around the library. {TEXT}'
            self.pages[MEMBER.replace('receive', name)] = document(body, name=name)
        for name, body in [('empty', 'Choose the correct feature first.'),
                           ('symbols', 'VALUE12345 ' * 20),
                           ('alias', TEXT.upper().replace('A', 'Ａ').replace(' ', '   '))]:
            self.pages[MEMBER.replace('receive', name)] = document(body, name=name)
        self.prepare()
        self.assertEqual(self.build()['urls'], 1)
        row = json.loads((self.out / 'pages.jsonl').read_text())
        self.assertIn(row['url'], {URL, URL.replace('receive', 'alias')})

    def test_preserve_method_and_field_names_without_their_signatures(self):
        fields = ('<h2 id="fields" class="fields section-header">Fields</h2>'
                  '<span id="structfield.limit" class="structfield section-header"><code>limit: u32</code></span>'
                  '<div class="docblock">Maximum queue depth.</div>')
        impl = ('<h2 id="implementations" class="section-header">Methods</h2>'
                '<section id="method.pause" class="method">'
                f'<a class="src rightside" href="../../{SOURCE}#9">Source</a>'
                '<h4 class="code-header">pub fn <a href="#method.pause">pause</a>()</h4></section>'
                '<div class="docblock">Suspend delivery.</div>')
        item = document(TEXT, name='Receiver', details=fields + impl, kind='struct')
        self.pages = {MEMBER.replace('fn.receive', 'struct.Receiver'): item, SOURCE: 'module'}
        self.prepare()
        self.build()
        row = json.loads((self.out / 'pages.jsonl').read_text())
        self.assertEqual(row['body'], TEXT + '\nlimit\nMaximum queue depth.\npause\nSuspend delivery.')

    def test_preserve_and_digest_all_package_notices_including_nested_licenses(self):
        self.files['src/tables/LICENSE-UNICODE'] = b'Tables license\n'
        self.files['src/tables/data.rs'] = b'// Source text\n'
        self.files['AUTHORS'] = b'Example Authors\n'
        self.prepare()
        report = self.build()
        entry = json.loads((self.out / 'manifest.jsonl').read_text())
        self.assertEqual(entry['license_dir'], 'licenses/async-lib-1.2.3')
        licenses = self.out / entry['license_dir']
        self.assertEqual({str(p.relative_to(licenses)) for p in licenses.rglob('*') if p.is_file()},
                         {'LICENSE-MIT', 'AUTHORS', 'NOTICE', 'src/tables/LICENSE-UNICODE'})
        for path, digest in report['notices_sha256'].items():
            self.assertEqual(hashlib.sha256((self.out / path).read_bytes()).hexdigest(), digest)
        self.assertEqual(len(report['notices_sha256']), 4)

    def test_reject_mismatched_headings_changelogs_and_redirect_scripts(self):
        doc = document(TEXT)
        for name, variant in [('mismatch', doc.replace('Function', 'Struct')),
                              ('redirect', document(TEXT, '<script>location.replace("somewhere")</script>')),
                              ('changelog', doc.replace('::channel', '::changelog'))]:
            with self.subTest(reason=name):
                self.out = self.root / name
                path = MEMBER.replace('/channel/', '/changelog/') if name == 'changelog' else MEMBER
                self.pages = {path: variant, SOURCE: 'module'}
                self.prepare()
                self.assertEqual(self.build()['urls'], 0)

    def test_remove_references_and_near_identical_copies_with_only_names_changed(self):
        for name in ('IncomingQueue', 'OutgoingQueue'):
            body = (f'The {name} stores messages. {TEXT}<h2 id="references">References</h2>'
                    '<ul><li>Linux</li><li>POSIX</li></ul>')
            self.pages[MEMBER.replace('receive', name)] = document(body, name=name)
        del self.pages[MEMBER]
        self.prepare()
        self.assertEqual(self.build()['urls'], 1)
        row = json.loads((self.out / 'pages.jsonl').read_text())
        self.assertEqual(row['body'], 'The IncomingQueue stores messages. ' + TEXT)

    def test_keep_references_used_by_a_later_section_and_specific_reference_topics(self):
        body = (f'<p>{TEXT}</p><h3 id="references-to-elements">References to elements</h3>'
                '<p>See the queue guide.</p><h2 id="references">References</h2>'
                '<ul><li>Channel manual</li></ul><h2 id="safety">Safety</h2>'
                '<p>Follow the manual above.</p>')
        self.pages[MEMBER] = document(body)
        self.prepare()
        self.build()
        row = json.loads((self.out / 'pages.jsonl').read_text())
        self.assertEqual(row['body'], TEXT + ' See the queue guide. Channel manual Follow the manual above.')

    def test_shared_sentences_cannot_turn_short_descriptions_into_articles(self):
        del self.pages[MEMBER]
        for name, phrase in [('read', 'Read a message.'), ('write', 'Write a message.'),
                             ('flush', 'Flush the queue.'), ('reset', 'Reset the channel.')]:
            self.pages[MEMBER.replace('receive', name)] = document(f'<p>{phrase}</p><p>{TEXT}</p>', name=name)
        self.prepare()
        self.assertEqual(self.build()['urls'], 0)

    def test_never_index_inherited_sections_if_attribute_order_changes(self):
        inherited = ("<h2 class='section-header' id='blanket-implementations'>Shared</h2>"
                     '<div class="docblock">Unrelated descriptions from other traits.</div>')
        self.pages[MEMBER] = document(TEXT, details=inherited)
        self.prepare()
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['body'], TEXT)

    def test_do_not_duplicate_a_field_name_already_at_the_start_of_its_description(self):
        fields = ('<h2 id="fields" class="fields section-header">Fields</h2>'
                  '<span id="structfield.limit" class="structfield section-header"><code>limit: u32</code></span>'
                  '<div class="docblock">limit describes the maximum queue depth.</div>')
        item = document(TEXT, name='Receiver', details=fields, kind='struct')
        self.pages = {MEMBER.replace('fn.receive', 'struct.Receiver'): item, SOURCE: 'module'}
        self.prepare()
        self.build()
        self.assertEqual(json.loads((self.out / 'pages.jsonl').read_text())['body'],
                         TEXT + '\nlimit describes the maximum queue depth.')

    def test_repeating_one_generated_sentence_for_many_variants_is_not_substantive(self):
        variants = ''.join(f'<div class="docblock">The archived counterpart of Queue::{name} '
                           'for use with an archived queue object.</div>'
                           for name in ('read', 'write', 'flush', 'reset'))
        self.pages[MEMBER] = document('An archived queue.', details=variants)
        self.prepare()
        self.assertEqual(self.build()['urls'], 0)


if __name__ == '__main__':
    unittest.main()
