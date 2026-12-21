"""Offline lifecycle of a staged update. Pass the path to rustxng-index."""
import fcntl
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from zipfile import ZipFile

from test_python_docs import ROOT, TUTORIAL, page

BIN = str(Path(sys.argv.pop(1)).resolve()) if __name__ == '__main__' else 'rustxng-index'
TOOL = Path(__file__).with_name('index_update.py')


def row(name, text='first', lang='en'):
    return dict(url='https://example.org/' + name, title='Manual', lang=lang, body=text)


class Stage(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.base = self.root / 'original'
        self.index('upsert-url', row('keep')['url'], '--title', 'Keep', '--body', 'untouched',
                   '--lang', 'en', directory=self.base)
        self.plan = self.root / 'plan.json'
        self.write_plan([row('a'), row('b')])

    def index(self, *args, directory):
        return json.loads(subprocess.check_output([BIN, *args, '--index', str(directory)]))

    def write_plan(self, rows, complete=True, theme='docs', version='1'):
        data = ''.join(json.dumps(r) + '\n' for r in rows).encode()
        (self.root / 'docs.jsonl').write_bytes(data)
        plan = dict(file='docs.jsonl', source='example', theme=theme, version=version, languages=['en'])
        if complete:
            plan['complete'] = dict(sha256=hashlib.sha256(data).hexdigest(), counts=dict(en=len(rows)))
        self.plan.write_text(json.dumps(plan))

    def stage(self, name, *args, success=True, base=None):
        out = self.root / name
        opts = args or ('--plan', self.plan)
        result = subprocess.run([sys.executable, TOOL, '--indexer', BIN, '--output', out,
                                 '--base', base or self.base, *opts], capture_output=True, text=True)
        if not success:
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn('Traceback', result.stderr)
            self.assertFalse(out.exists())
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        if report.get('skipped'):
            self.assertFalse(out.exists())
        else:
            self.base = out
        return report

    def inventory(self):
        return self.index('inventory', directory=self.base / 'index')

    def test_idempotence_move_and_replacement_keep_unrelated_urls(self):
        original = self.base
        self.assertEqual(self.stage('first')['added'], 2)
        state = json.loads((self.base / 'sources.json').read_text())
        self.assertEqual(state['scopes']['example/docs/en']['version'], '1')
        same = self.stage('same')
        self.assertEqual((same['added'], same['changed'], same['removed']), (0, 0, 0))
        self.write_plan([row('new'), row('b', 'second')], version='2')
        result = self.stage('move')
        self.assertEqual((result['added'], result['changed'], result['removed']), (1, 1, 1))
        self.assertEqual(result['moved'], 1)
        self.assertEqual(set(self.inventory()), {row(k)['url'] for k in ['keep', 'b', 'new']})
        self.assertEqual(len(self.index('inventory', directory=original)), 1)
        self.assertTrue(self.stage('later', '--plan', self.plan, '--due')['skipped'])

    def test_incomplete_source_and_shared_theme_are_not_deletion_evidence(self):
        self.stage('first')
        self.write_plan([row('a')], theme='secondary')
        self.stage('shared')
        self.write_plan([row('new')], complete=False)
        self.assertEqual(self.stage('part')['removed'], 0)
        self.assertEqual(len(self.inventory()), 4)
        self.write_plan([row('new')])
        result = self.stage('all')
        self.assertEqual((result['removed'], result['retained_shared']), (1, 1))
        self.assertIn(row('a')['url'], self.inventory())

    def test_lock_stale_staging_bad_manifest_and_source_truncation(self):
        (self.root / '.stage-aborted').mkdir()
        self.stage('restart')
        with (self.root / '.index-update.lock').open('a') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.stage('busy', success=False)
        (self.root / 'docs.jsonl').write_text(json.dumps(row('a')) + '\n')
        self.stage('short', success=False)
        self.write_plan([row('bad#fragment')])
        self.stage('invalid', success=False)
        self.write_plan([row('a'), row('a')])
        self.stage('invalid', success=False)
        self.assertEqual(len(self.inventory()), 3)

    def test_pair_required_for_python_and_inconsistent_releases_rejected(self):
        args = ('--python', '3.15', '--archives', self.root, '--expected-pairs', '1')
        for lang in ['en', 'ja']:
            with ZipFile(self.root / (lang + '.zip'), 'w') as archive:
                archive.writestr(ROOT + TUTORIAL, page(lang, 'test テスト'))
            if lang == 'en':
                self.stage('one', *args, success=False)
        self.assertEqual(self.stage('pair', *args)['added'], 2)
        self.assertTrue(self.stage('cached', *args)['reused_manifest'])
        self.index('delete-url', 'https://docs.python.org/3/tutorial/index.html', directory=self.base / 'index')
        repaired = self.stage('repaired', *args)
        self.assertFalse(repaired['reused_manifest'])
        self.assertEqual(repaired['added'], 1)
        with ZipFile(self.root / 'en.zip', 'w') as archive:
            archive.writestr(ROOT + TUTORIAL, page('en', 'changed', release='3.15.4'))
        self.stage('mismatch', *args, success=False)
        self.assertEqual(len(self.inventory()), 3)


if __name__ == '__main__':
    unittest.main()
