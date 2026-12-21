"""Exercise actual USearch files with a deterministic, local encoder."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import numpy as np

import local_vectors as vectors


A, B, C = ('https://manual.example/' + name for name in 'abc')


def document(url, title, version=1):
    return dict(url=url, hash=version, fingerprint=version + len(title), lang='en', input=title)


class Embedder:
    def __init__(self, model, _directory):
        self.model = model

    def encode(self, texts, query=False):
        matrix = np.zeros((len(texts), vectors.MODELS[self.model]['width']), dtype='float32')
        for n, text in enumerate(texts):
            matrix[n, 0 if text == 'guide' else 1] = 1
        return matrix


class Builds(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.scope = self.root / 'scope.json'
        self.scope.write_text(json.dumps(dict(theme='docs', agents=['ci'], urls=[A, B])))
        self.rows = [document(A, 'guide'), document(B, 'other'), document(C, 'private')]
        encoder = patch.object(vectors.runtime, 'Encoder', Embedder)
        encoder.start()
        self.addCleanup(encoder.stop)

    def build(self, name, rows=None, *, model='e5', previous=None):
        return vectors.build(self.rows if rows is None else rows, self.scope, self.root, model,
                             self.root / name, self.root / previous if previous else None)

    def lookup(self, name, *, model='e5'):
        reader = vectors.runtime.Reader(self.root / name, self.root, model, vectors.checksum(self.scope))
        return [hit['url'] for hit in reader.query('guide')]

    def test_incremental_reuse_update_delete_model_switch_and_recovery(self):
        first = self.build('a')
        self.assertEqual((first['documents'], first['embedded'], first['reused']), (2, 2, 0))
        self.assertEqual(self.lookup('a'), [A, B])
        self.assertNotIn('guide', (self.root / 'a/manifest.json').read_text())
        new = self.build('b', [self.rows[0], document(B, 'changes', version=2)], previous='a')
        self.assertEqual((new['embedded'], new['reused'], new['removed']), (1, 1, 0))
        shrink = self.build('c', self.rows[1:], previous='b')
        self.assertEqual((shrink['documents'], shrink['removed']), (1, 1))
        self.assertEqual(self.lookup('c'), [B])
        switched = self.build('d', self.rows[1:], previous='c', model='bge')
        self.assertEqual((switched['embedded'], switched['reused']), (1, 0))
        self.assertEqual(self.lookup('d', model='bge'), [B])
        with self.assertRaises(ValueError):
            self.lookup('d')
        # Reopening the old generation is a read-only rollback.
        self.assertEqual(self.lookup('a'), [A, B])

    def test_last_deletion_produces_an_empty_generation_without_reembedding(self):
        self.build('a')
        with patch.object(Embedder, '__init__', side_effect=AssertionError('no model needed')):
            same = self.build('b', previous='a')
            self.assertEqual((same['embedded'], same['reused']), (0, 2))
            last = self.build('c', self.rows[2:], previous='b')
            self.assertEqual((last['documents'], last['embedded'], last['removed']), (0, 0, 2))
        self.assertEqual(self.lookup('c'), [])

    def test_changed_scope_or_corruption_is_rejected(self):
        self.build('a')
        original = self.scope.read_text()
        self.scope.write_text(original.replace('docs', 'other'))
        with self.assertRaises(ValueError):
            self.lookup('a')
        self.scope.write_text(original)
        matrix = self.root / 'a/vectors.f16'
        matrix.write_bytes(bytes(matrix.stat().st_size))
        with self.assertRaises(ValueError):
            self.lookup('a')
        with self.assertRaises(ValueError):
            self.build('b', previous='a')
        self.assertFalse((self.root / 'b').exists())

    def test_failed_build_never_replaces_a_readable_generation(self):
        self.build('a')
        with self.assertRaises(ValueError):
            self.build('a')
        with self.assertRaises(ValueError):
            self.build('new', [self.rows[0]] * 2)
        with patch.object(Embedder, 'encode', side_effect=RuntimeError):
            with self.assertRaises(RuntimeError):
                self.build('new')
        self.assertFalse((self.root / 'new').exists())
        self.assertEqual(self.lookup('a'), [A, B])

    def test_operator_downloads_and_embedded_worker_pin_the_same_files(self):
        pins = json.loads((Path(__file__).resolve().parents[1] / 'docs/vector-models.json').read_text())
        self.assertEqual(pins.keys(), vectors.MODELS.keys())
        for model, files in pins.items():
            for name in ('model.onnx', 'tokenizer.json'):
                self.assertEqual(files[name]['sha256'], vectors.MODELS[model][name])
                self.assertRegex(files[name]['url'], r'^https://huggingface[.]co/[^/]+/[^/]+/resolve/[a-f0-9]{40}/')

    def test_reject_nontext_scopes_before_generating_private_files(self):
        for extra in ({'agents':[None]}, {'theme':True}, {'theme':' '}, {'urls':[None]}, {'urls':[A,A]}):
            policy = dict(theme='docs', agents=['ci'], urls=[A])
            self.scope.write_text(json.dumps(dict(policy, **extra)))
            with self.assertRaises(ValueError):
                self.build('bad')

    def test_model_files_are_checked_before_runtime_load(self):
        with self.assertRaises(ValueError):
            vectors.runtime.verify_files(self.root, 'e5')


if __name__ == '__main__':
    unittest.main()
