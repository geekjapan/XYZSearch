"""Publisher tests on disposable v4 indexes. Real ranking checks run in exercise_release.py."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import index_release as release
import quality_gate

BIN = Path(sys.argv.pop(1)).resolve() if __name__ == '__main__' else Path('target/debug/rustxng-index')


def passing():
    ranks = {key: 1 for keys, _, _ in quality_gate.CASES for key in keys}
    return dict(benchmark=quality_gate.BENCHMARK, passed=True, measured=90, errors={}, failures=[],
                ranks=ranks, **quality_gate.summarize(ranks))


class Publisher(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.store, self.candidate = self.root / 'store', self.root / 'candidate'
        self.candidate.mkdir()
        self.sources = self.candidate / 'sources.json'
        self.sources.write_text('{"schema":1,"scopes":{}}')
        self.write('original')
        self.argv = ['--store', str(self.store), '--indexer', str(BIN),
                     '--binary', str(BIN.with_name('xyzsearch'))]

    def write(self, text):
        subprocess.run([BIN, 'upsert-url', 'https://example.org/', '--title', text, '--lang', 'en',
                        '--body', 'manual', '--index', self.candidate / 'index'],
                       check=True, stdout=subprocess.DEVNULL)

    def publish(self, *extra, quality=None):
        with patch.object(release, 'measure', return_value=quality if quality is not None else passing()):
            return release.execute(['publish', *self.argv, '--candidate', str(self.candidate),
                                    '--expected-docs', '1', *extra])['active']

    def test_approval_failure_full_disk_or_missing_baseline_keeps_current(self):
        first = self.publish('--bootstrap')
        self.write('second')
        for kwargs in [dict(passed=False), dict(measured=89), dict(hits_at_5=dict(ja=37,en=40))]:
            with self.assertRaises(ValueError):
                self.publish(quality=dict(passing(), **kwargs))
        with self.assertRaises(ValueError):
            self.publish('--reserve-bytes', str(2**60))
        with self.assertRaises(ValueError):
            self.publish('--expected-docs','2')
        with self.assertRaises(ValueError):
            self.publish('--bootstrap')
        self.assertEqual(release.execute(['status', *self.argv])['active'], first)
        self.assertEqual(len(list((self.store / 'generations').iterdir())), 1)

    def test_switch_rollback_and_recovery_validate_the_files(self):
        a = self.publish('--bootstrap')
        self.write('updated')
        b = self.publish()
        self.assertNotEqual(a, b)
        status = release.execute(['status', *self.argv])
        self.assertEqual((status['active'], status['previous']), (b, a))
        self.assertEqual(release.execute(['rollback', *self.argv])['active'], a)
        (self.store / 'generations' / b / 'sources.json').write_text('{}')
        with self.assertRaises(ValueError):
            release.execute(['rollback', *self.argv])
        self.assertEqual((self.store / 'xyz-active').read_text().splitlines()[0], a)

    def test_rollback_from_corruption_preserves_the_good_recovery_pointer(self):
        a = self.publish('--bootstrap')
        self.write('updated')
        b = self.publish()
        (self.store / 'generations' / b / 'sources.json').write_text('{}')
        result = release.execute(['rollback', *self.argv])
        self.assertEqual(result, dict(active=a, previous=None))
        self.assertEqual(release.execute(['status', *self.argv]), result)
        self.assertEqual((self.store / 'xyz-previous').read_text().splitlines(), [a])
        self.assertEqual((self.store / 'xyz-active').read_text().splitlines(), [a])

    def test_release_is_immutable_to_maintenance_and_embedding_operations(self):
        a = self.publish('--bootstrap')
        index = self.store / 'generations' / a / 'index'
        backup = self.root / 'backup'
        release.command(BIN, self.candidate / 'index', 'backup', backup)
        for action, options in [('restore', [backup]), ('migrate', []), ('compact', []),
                                ('embed', ['--embedding-model', 'test', '--allow-private-embedding-url',
                                           '--embedding-url', 'http://127.0.0.1:1/embeddings'])]:
            with self.subTest(action=action):
                result = subprocess.run([BIN, action, '--index', index, *options], capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b'read-only', result.stderr)
        self.assertEqual(release.execute(['status', *self.argv])['active'], a)

    def test_an_interrupted_third_switch_preserves_the_previous_rollback(self):
        first = self.publish('--bootstrap')
        self.write('second')
        second = self.publish()
        self.write('third')
        replace = release.os.replace
        def interrupt(src, dest):
            if dest == self.store / 'xyz-active':
                raise InterruptedError()
            return replace(src, dest)
        with patch('os.replace', side_effect=interrupt), self.assertRaises(InterruptedError):
            self.publish()
        status = release.execute(['status', *self.argv])
        self.assertEqual((status['active'], status['previous']), (second, first))

    def test_real_gate_rejects_a_valid_but_irrelevant_index(self):
        with self.assertRaisesRegex(ValueError, 'quality'):
            release.execute(['publish', *self.argv, '--candidate', str(self.candidate),
                             '--expected-docs', '1', '--bootstrap'])
        self.assertFalse((self.store / 'xyz-active').exists())

    def test_interrupted_switch_leaves_current_or_new_generation_usable(self):
        a = self.publish('--bootstrap')
        self.write('second')
        for after in [False, True]:
            replace = release.os.replace
            def interrupt(src, dest):
                if dest == self.store / 'xyz-active':
                    if after:
                        replace(src, dest)
                    raise InterruptedError()
                return replace(src, dest)
            with patch('os.replace', side_effect=interrupt), self.assertRaises(InterruptedError):
                self.publish()
            status = release.execute(['status', *self.argv])
            self.assertEqual(status['active'] != a, after)
            self.assertEqual(status['previous'], a if after else None)
            inventory = json.loads(subprocess.check_output([BIN, 'inventory', '--index', self.store]))
            self.assertEqual(list(inventory), ['https://example.org/'])


if __name__ == '__main__':
    unittest.main()
