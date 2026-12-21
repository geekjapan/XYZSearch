# SPDX-License-Identifier: AGPL-3.0-or-later
"""One locally installed ONNX model, a checked USearch matrix and a JSON line protocol."""
import argparse
import hashlib
import json
from pathlib import Path
import sys

import numpy as np
from usearch.index import search


MAX_ROWS = 100_000
MAX_MANIFEST_BYTES = 64 << 20
TOKENS = 64
RECIPE = 'title200-snippet300-tokens64-e5mean-bgecls-v1'
MODELS = {
    'e5': {
        'width': 384,
        'model.onnx': 'dd476dd0c2514e9b9be83aeb3853fac0763e0bdf4a71645407587d77c48a2d88',
        'tokenizer.json': '0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39',
    },
    'bge': {
        'width': 1024,
        'model.onnx': 'a206e10e995aa2a833924bcd725ba5dd6c3425cd34bac3cf2b5677cd2a1c51d6',
        'tokenizer.json': '6710678b12670bc442b99edc952c4d996ae309a7020c1fa0096dd245c2faf790',
    },
}


def check(ok, reason):
    if not ok:
        raise ValueError(reason)


def checksum(path):
    with path.open('rb') as source:
        return hashlib.file_digest(source, 'sha256').hexdigest()


def verify_files(models, model):
    for name in ('model.onnx', 'tokenizer.json'):
        path = models / model / name
        check(path.is_file() and path.stat().st_size < 1 << 30
              and checksum(path) == MODELS[model][name], 'missing_or_changed_model')


class Encoder:
    def __init__(self, model, directory):
        verify_files(directory, model)
        import onnxruntime as ort
        from tokenizers import Tokenizer
        self.model = model
        self.tokenizer = Tokenizer.from_file(str(directory / model / 'tokenizer.json'))
        self.tokenizer.enable_truncation(max_length=TOKENS)
        self.tokenizer.enable_padding(pad_id=self.tokenizer.token_to_id('<pad>'), pad_token='<pad>')
        options = ort.SessionOptions()
        options.intra_op_num_threads = 4
        options.inter_op_num_threads = 1
        options.add_session_config_entry('session.intra_op.allow_spinning', '0')
        self.session = ort.InferenceSession(str(directory / model / 'model.onnx'), sess_options=options,
                                            providers=['CPUExecutionProvider'])

    def encode(self, texts, query=False):
        prefix = ('query: ' if query else 'passage: ') if self.model == 'e5' else ''
        tokens = self.tokenizer.encode_batch([prefix + text for text in texts])
        mask = np.array([t.attention_mask for t in tokens], dtype=np.int64)
        inputs = dict(input_ids=np.array([t.ids for t in tokens], dtype=np.int64), attention_mask=mask)
        if self.model == 'e5':
            inputs['token_type_ids'] = np.zeros_like(mask)
        hidden = self.session.run(['last_hidden_state'], inputs)[0]
        if self.model == 'bge':
            dense = hidden[:, 0]
        else:
            weights = mask[..., None].astype('float32')
            dense = (hidden * weights).sum(axis=1) / weights.sum(axis=1)
        lengths = np.linalg.norm(dense, axis=1, keepdims=True)
        check(dense.shape == (len(texts), MODELS[self.model]['width'])
              and np.isfinite(lengths).all() and (lengths > 0).all(), 'invalid_embedding')
        return dense / lengths


def load(directory):
    path = directory / 'manifest.json'
    digest = directory / 'manifest.sha256'
    check(path.stat().st_size <= MAX_MANIFEST_BYTES and digest.stat().st_size == 64
          and digest.read_text() == checksum(path), 'invalid_manifest')
    manifest = json.loads(path.read_bytes())
    model = manifest['model']
    rows = manifest['documents']
    matrix = directory / 'vectors.f16'
    check(manifest['recipe'] == RECIPE and model in MODELS and manifest['encoder'] == MODELS[model]
          and len(rows) <= MAX_ROWS and len({r['url'] for r in rows}) == len(rows)
          and matrix.stat().st_size == len(rows) * MODELS[model]['width'] * 2
          and checksum(matrix) == manifest['vectors'], 'invalid_generation')
    shape = (len(rows), MODELS[model]['width'])
    if not rows:
        return manifest, np.empty(shape, dtype='<f2')
    return manifest, np.memmap(matrix, mode='r', dtype='<f2', shape=shape)


class Reader:
    def __init__(self, generation, models, model, scope_hash):
        manifest, self.matrix = load(generation)
        check(manifest['model'] == model and manifest['scope'] == scope_hash, 'different_model_or_scope')
        self.rows = manifest['documents']
        self.encoder = Encoder(model, models) if self.rows else None

    def query(self, text):
        check(isinstance(text, str) and 0 < len(text.encode()) <= 16384, 'invalid_request')
        if not self.rows:
            return []
        vector = self.encoder.encode([text], query=True)[0].astype('<f2')
        hits = search(self.matrix, vector, count=min(40, len(self.rows)), metric='cos', exact=True, threads=1)
        return [dict(self.rows[int(key)], similarity=1.0 - float(distance))
                for key, distance in zip(hits.keys, hits.distances)]


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--scope-hash', required=True)
    parser.add_argument('--generation', required=True, type=Path)
    parser.add_argument('--model', required=True, choices=MODELS)
    parser.add_argument('--models', required=True, type=Path)
    args = parser.parse_args()
    reader = Reader(args.generation, args.models, args.model, args.scope_hash)
    for line in sys.stdin:
        result = reader.query(json.loads(line))
        print(json.dumps(result, ensure_ascii=False), flush=True)
