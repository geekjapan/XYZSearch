"""Exercise the offline converter with small, local publication lists and archives."""
import hashlib
from io import BytesIO
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zlib

import system_archives as system


class SystemArchives(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / 'out'

    def prepare(self, source, files, publication):
        pin = json.loads(system.PINS.read_text())[source]
        path = self.root / pin['archive']
        with tarfile.open(path, 'w:xz' if path.suffix == '.xz' else 'w:gz') as archive:
            for name, text in {**files, **dict.fromkeys(pin['licenses'].values(), 'license text')}.items():
                entry = tarfile.TarInfo(pin['root'] + '/' + name)
                data = text.encode()
                entry.size = len(data)
                archive.addfile(entry, BytesIO(data))
        pin['archive_sha256'] = hashlib.sha256(path.read_bytes()).hexdigest()
        for name, data in publication.items():
            (self.root / name).write_bytes(data if isinstance(data, bytes) else data.encode())
        for url in [pin['url'], *pin['publication'].values()]:
            (self.root / (url.split('/')[2] + '.robots')).write_text('User-agent: *\n')
        pins = self.root / 'pins.json'
        pins.write_text(json.dumps({source: pin}))
        self.enterContext(patch.object(system, 'PINS', pins))
        return path

    def test_only_allowed_published_docs_are_paired_with_their_source(self):
        en = 'https://kubernetes.io/docs/'
        ja = 'https://kubernetes.io/ja/docs/'
        public = 'Pod groups {{< glossary_tooltip text="containers" term_id="container" >}} ' * 6
        english = '---\ntitle: Pods\n---\n' + public + '\n<!-- hidden -->\n```\nprivate()\n```'
        japanese = '---\ntitle: "Podの管理"\n---\n' + '関連するコンテナをひとまとめに管理できます。' * 5
        files = {'content/ja/docs/pods/index.md': japanese,
                 'content/en/docs/pods/_index.md': english,
                 'content/en/docs/mirror.md': english,
                 'content/en/docs/private/notes.md': english,
                 'content/en/docs/unpublished.md': english,
                 'content/en/docs/draft.md': english.replace('title:', 'draft: true\ntitle:'),
                 'content/ja/docs/fallback.md': english}
        self.prepare('kubernetes', files, {
            'en.sitemap.xml': sitemap(en, 'pods', 'private/notes', 'mirror', 'draft'),
            'ja.sitemap.xml': sitemap(ja, 'pods', 'fallback')})
        (self.root / 'kubernetes.io.robots').write_text('User-agent: *\nDisallow: /docs/*/notes/\n')
        summary = system.build(self.root, self.out)
        pages = records(self.out / 'pages.jsonl')
        manifest = records(self.out / 'manifest.jsonl')
        self.assertEqual([row['url'] for row in pages], [en + 'pods/', ja + 'pods/'])
        self.assertEqual(pages[0]['body'], ('Pod groups containers ' * 6).strip())
        self.assertEqual(pages[1]['title'], 'Podの管理')
        self.assertEqual([m['url'] for m in manifest], [p['url'] for p in pages])
        self.assertEqual(manifest[0]['license'], 'CC-BY-4.0')
        self.assertEqual(manifest[0]['path'], 'content/en/docs/pods/_index.md')
        self.assertEqual(manifest[1]['body_sha256'], hashlib.sha256(pages[1]['body'].encode()).hexdigest())
        counts = summary['sources']['kubernetes']
        self.assertEqual(counts['duplicate_body'], 1)
        self.assertEqual(counts['robots_denied'], 1)
        self.assertEqual(counts['not_published'], 1)
        self.assertEqual(summary['urls'], 2)

    def test_markdown_skips_restricted_html_but_keeps_documentation_examples(self):
        base = 'https://kubernetes.io/docs/'
        text = '---\ntitle: Pods\n---\n' + 'A pod shares storage and networking resources. ' * 3
        tag = '<meta name=robots content="nosnippet">'
        files = {'content/en/docs/example.md': text + f'Example: `{tag}`',
                 'content/en/docs/marked.md': text + '<span data-nosnippet>Private content</span>',
                 'content/en/docs/limited.md': text + '<meta name=XYZSearch content="max-snippet: 10">Secret'}
        self.prepare('kubernetes', files, {
            'en.sitemap.xml': sitemap(base, 'example', 'marked', 'limited'),
            'ja.sitemap.xml': sitemap('https://kubernetes.io/ja/docs/', 'pods')})
        system.build(self.root, self.out)
        self.assertEqual([row['url'] for row in records(self.out / 'pages.jsonl')], [base + 'example/'])

    def test_kubeadm_commands_and_api_fields_survive_but_not_the_smoke_test(self):
        command = 'reference/setup-tools/kubeadm/generated/kubeadm_certs/kubeadm_certs_check-expiration'
        setup = '<!--\nThe file is auto-generated from the Go source code -->\n'
        api = ('---\ntitle: Binding\n---\n## Binding {#Binding}\n<table>\n'
               '    <tr><td>apiVersion</td><td>The versioned schema of this object. '
               'Servers translate recognized schemas to their internal value.</td></tr></table>')
        self.prepare('kubernetes', {
            'content/en/docs/test.md': api.replace('Binding', 'Smoke test'),
            'content/en/docs/' + command + '.md': setup + 'Show the expiration of certificates. ' * 3,
            'content/en/docs/binding.md': api,
        }, {'en.sitemap.xml': sitemap('https://kubernetes.io/docs/', 'test', command, 'binding'),
            'ja.sitemap.xml': sitemap('https://kubernetes.io/ja/docs/', 'pods')})
        system.build(self.root, self.out)
        binding, certs = records(self.out / 'pages.jsonl')
        self.assertIn('apiVersion The versioned schema', binding['body'])
        self.assertNotIn('{#', binding['body'])
        self.assertEqual(certs['title'], 'kubeadm certs check-expiration')

    def test_bad_policy_hash_or_member_leaves_no_output(self):
        archive = self.prepare('kubernetes', {'content/en/docs/../private.md': 'untrusted'}, {
            'en.sitemap.xml': sitemap('https://kubernetes.io/docs/', 'pods'),
            'ja.sitemap.xml': sitemap('https://kubernetes.io/ja/docs/', 'pods')})
        policy = self.root / 'codeload.github.com.robots'
        for rules in ('', '<html>login</html>', 'User-agent: *\nDisallow: /*/*/tar.gz/*'):
            policy.write_text(rules)
            with self.assertRaisesRegex(ValueError, 'disallowed'):
                system.build(self.root, self.out)
            self.assertFalse(self.out.exists())
        policy.rename(self.root / 'codeload.github.com.robots.404')
        (self.root / 'codeload.github.com.robots.404').write_text('404\n')
        with self.assertRaisesRegex(ValueError, 'archive path'):
            system.build(self.root, self.out)
        self.assertFalse(self.out.exists())
        archive.write_bytes(b'invalid')
        with self.assertRaisesRegex(ValueError, 'invalid archive'):
            system.build(self.root, self.out)
        self.assertFalse(self.out.exists())
        self.out.mkdir()
        with self.assertRaises(FileExistsError):
            system.build(self.root, self.out)

    def test_kernel_requires_matching_sphinx_docs_version_and_file_license(self):
        header = (b'# Sphinx inventory version 2\n# Project: The Linux Kernel\n# Version: 7.4.0\n'
                  b'# The remainder of this file is compressed using zlib.\n')
        inventory = header + zlib.compress(
            b'driver/usb std:doc -1 driver/usb.html USB driver model\n'
            b'driver/bus std:doc -1 driver/bus.html Bus model\n'
            b'driver/link std:doc -1 driver/link.html USB models\n'
            b'driver/hub std:doc -1 driver/different.html Hub\n'
            b'driver/pci std:label -1 driver/pci.html PCI\n')
        body = ('.. SPDX-License-Identifier: (GPL-2.0+ OR MIT)\n\n'
                'USB driver model\n================\n\n:Author: A. Writer <x@example.invalid>\n'
                'Devices register callbacks in :c:func:`usb_register`. Each USB interface '
                'binds to a driver that handles the detected device.\n\n'
                '.. code-block:: c\n\n   dangerous();\n\n.. include:: /private\n')
        self.prepare('linux', {'Documentation/driver/usb.rst': body,
                               'Documentation/driver/link.rst': '.. SPDX-License-Identifier: GPL-2.0\n'
                                   'USB models\nLiteral include of ``tools/Documentation/long-path-to-example-data.txt``.',
                               'Documentation/driver/bus.rst': body.partition('\n')[2],
                               'Documentation/driver/hub.rst': body,
                               'Documentation/driver/pci.rst': body}, {'objects.inv': inventory})
        counts = system.build(self.root, self.out)['sources']['linux']
        page, = records(self.out / 'pages.jsonl')
        self.assertEqual(page['url'], 'https://docs.kernel.org/driver/usb.html')
        self.assertEqual(page['title'], 'USB driver model')
        self.assertIn('in usb_register.', page['body'])
        self.assertNotRegex(page['body'], 'dangerous|private|SPDX|==|:Author:|example.invalid')
        self.assertIn('A. Writer', records(self.out / 'manifest.jsonl')[0]['credit'])
        self.assertEqual(records(self.out / 'manifest.jsonl')[0]['license'], 'GPL-2.0-or-later')
        self.assertEqual(counts['unsupported_license'], 1)
        self.assertEqual(counts['insufficient_prose'], 1)
        self.assertEqual(counts['not_published'], 2)
        (self.root / 'objects.inv').write_bytes(inventory.replace(b'7.4.0', b'7.3.0'))
        with self.assertRaises(ValueError):
            system.build(self.root, self.root / 'stale')

    def test_manual_index_must_allow_following_its_links(self):
        index = '<a id="systemd"></a><pre><a href="man1/systemctl.1.html">systemctl(1)</a></pre>'
        self.prepare('systemd', {}, {'man-index.html': index})
        for rule in ('none,foo', 'nofollow', 'noindex'):
            with self.subTest(rule=rule):
                (self.root / 'man-index.html').write_text(f'<head><meta name="robots" content="{rule}"></head>{index}')
                with self.assertRaisesRegex(ValueError, 'unconfirmed manual index'):
                    system.build(self.root, self.root / rule)

    def test_roff_uses_real_man_pages_and_never_follows_includes(self):
        doc = r'''.\" Copyright 2000, Manual Authors
.\" SPDX-License-Identifier: Linux-man-pages-copyleft
.TH open 2
.SH NAME
open \- open or create a file
.SH SYNOPSIS
.B hidden_signature
.SH DESCRIPTION
The
.BR open ()
system call opens a file at the pathname supplied by the calling process. \" private note
For example, \%/proc/\:sys/\:kernel.
.so man2/alias.2
.EX
hidden_example()
.EE
'''
        index = ('Tarball: man-pages-6.20.tar.gz<a id="man-pages"></a><pre>'
                 '<a href="man2/open.2.html">open(2)</a><a href="man2/alias.2.html">alias(2)</a>'
                 '</pre><a id="other"></a><pre><a href="man2/read.2.html">read(2)</a></pre>')
        self.prepare('man-pages', {'man/man2/open.2': doc, 'man/man2/alias.2': '.so man2/open.2\n',
                                   'man/man2/read.2': doc.replace('open', 'read')}, {'man-index.html': index})
        counts = system.build(self.root, self.out)['sources']['man-pages']
        row, = records(self.out / 'pages.jsonl')
        self.assertEqual(row['url'], 'https://man7.org/linux/man-pages/man2/open.2.html')
        self.assertIn('The open() system call', row['body'])
        self.assertIn('/proc/sys/kernel', row['body'])
        self.assertNotRegex(row['body'], r'alias|hidden|\.SH|SPDX|private')
        self.assertIn('Manual Authors', records(self.out / 'manifest.jsonl')[0]['credit'])
        self.assertEqual(counts['not_published'], 1)
        self.assertEqual(counts['alias'], 1)

    def test_systemd_uses_the_primary_refentry_without_processing_external_xml(self):
        xml = '''<?xml version="1.0"?>
<!DOCTYPE refentry [<!ENTITY private SYSTEM "file:///etc/hostname">]>
<!-- SPDX-License-Identifier: LGPL-2.1-or-later -->
<refentry id="systemctl" xmlns:xi="http://www.w3.org/2001/XInclude">
  <refmeta><refentrytitle>systemctl</refentrytitle><manvolnum>1</manvolnum></refmeta>
  <refnamediv><refname>systemctl</refname><refname>alias</refname>
    <refpurpose>Control <emphasis>system</emphasis> services</refpurpose></refnamediv>
  <refsect1><title>Description</title>
    <para><command>systemctl</command> lists the service units managed by
      <citerefentry><refentrytitle>systemd</refentrytitle><manvolnum>1</manvolnum></citerefentry>.
      It can also stop and start a service. &private;</para>
    <xi:include href="file:///etc/hostname"/>
    <programlisting>invisible code</programlisting>
  </refsect1>
</refentry>'''
        index = ('<a id="systemd"></a><pre><a href="man1/systemctl.1.html">systemctl(1)</a>'
                 '<a href="man1/alias.1.html">alias(1)</a></pre>')
        self.prepare('systemd', {'man/systemctl.xml': xml, 'man/alias.xml': xml}, {'man-index.html': index})
        system.build(self.root, self.out)
        row, = records(self.out / 'pages.jsonl')
        self.assertEqual(row['url'], 'https://man7.org/linux/man-pages/man1/systemctl.1.html')
        self.assertEqual(row['title'], 'systemctl(1)')
        self.assertEqual(row['body'], 'Control system services Description systemctl lists the service units '
                         'managed by systemd(1). It can also stop and start a service.')


def sitemap(prefix, *paths):
    return '<urlset>' + ''.join(f'<url><loc>{prefix}{path}/</loc></url>' for path in paths) + '</urlset>'


def records(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


if __name__ == '__main__':
    unittest.main()
