"""Only approved source records and unique in-scope documents may extend a generation."""

import json
import unittest
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

from index_update import fingerprint
from scale_corpus import prepare


def page(label, body=None):
    return {
        'url': f'https://docs.example/{label}',
        'title': label,
        'lang': 'en',
        'body': body or (f'The manual about {label} explains the service model. ' * 3).strip(),
    }


class ScaleTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.source = self.root / 'source'
        self.source.mkdir()
        self.index = self.root / 'inventory.json'
        self.current = self.root / 'existing.jsonl'
        self.next = self.root / 'candidate'
        first = page('one')
        self.current.write_text(json.dumps(first) + '\n')
        self.index.write_text(json.dumps({first['url']: {'lang': 'en', 'hash': fingerprint(first)}}))

    def bundle(self, rows):
        records = [
            {
                'source': 'api',
                'path': r['title'],
                'revision': 'a1',
                'credit': 'Project',
                'license': 'MIT',
                'license_url': 'https://docs.example/license',
                'url': r['url'],
                'title': r['title'],
                'lang': r['lang'],
                'changes': 'Plain text',
                'body_sha256': sha256(r['body'].encode()).hexdigest(),
            }
            for r in rows
        ]
        report = {}
        for name, data in [('pages', rows), ('manifest', records)]:
            path = self.source / (name + '.jsonl')
            path.write_text(''.join(json.dumps(x) + '\n' for x in data))
            report[name + '_sha256'] = sha256(path.read_bytes()).hexdigest()
        (self.source / 'report.json').write_text(json.dumps(report))

    def build(self, target):
        return prepare(self.index, [self.current], [self.source], self.next, target)

    def test_quota_excludes_duplicates_and_rejects_a_shortage(self):
        self.bundle([page('one'), page('copy', page('one')['body'].upper()), page('two')])
        with self.assertRaisesRegex(ValueError, 'eligible'):
            self.build(3)
        self.assertFalse(self.next.exists())
        summary = self.build(2)
        self.assertEqual(summary['duplicate_url'], 1)
        self.assertEqual(summary['duplicate_body'], 1)
        self.assertEqual(summary['selected'], 2)
        self.assertEqual(len((self.next / 'additions.jsonl').read_text().splitlines()), 1)

    def test_later_steps_keep_the_previous_set_and_do_not_overwrite_it(self):
        self.bundle([page('two'), page('three'), page('four')])
        self.build(2)
        with self.assertRaises(FileExistsError):
            self.build(3)
        current = self.next / 'pages.jsonl'
        self.index.write_text(
            json.dumps(
                {
                    p['url']: {'lang': p['lang'], 'hash': fingerprint(p)}
                    for p in map(json.loads, current.read_text().splitlines())
                }
            )
        )
        second = self.root / 'second'
        report = prepare(self.index, [current], [self.source], second, 4)
        self.assertEqual(report['added'], 2)
        self.assertTrue((second / 'pages.jsonl').read_bytes().startswith(current.read_bytes()))

    def test_proof_covers_languages_attribution_inventory_and_document_set(self):
        from scale_corpus import validate_selection

        self.bundle([page('two'), page('three')])
        summary = self.build(3)
        inventory = json.loads(self.index.read_text())
        validate_selection(self.next, summary, inventory)
        for bad in (
            dict(summary, languages={'ja': 3}),
            dict(summary, hosts={}),
            dict(summary, added=1),
            dict(summary, removed=[page('one')['url']]),
        ):
            with self.assertRaises(ValueError):
                validate_selection(self.next, bad, inventory)
        with self.assertRaises(ValueError):
            validate_selection(self.next, summary, {})
        (self.next / 'manifest.jsonl').write_text('{}')
        with self.assertRaisesRegex(ValueError, 'manifest'):
            validate_selection(self.next, summary, inventory)

    def test_corrupt_inputs_and_wrong_generation_fail_before_creating_files(self):
        self.bundle([page('two')])
        (self.source / 'manifest.jsonl').write_text('[]')
        with self.assertRaisesRegex(ValueError, 'manifest'):
            self.build(2)
        self.bundle([page('two')])
        self.index.write_text('{}')
        with self.assertRaisesRegex(ValueError, 'inventory'):
            self.build(2)
        self.assertFalse(self.next.exists())


if __name__ == '__main__':
    unittest.main()
