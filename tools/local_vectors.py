"""Offline CPU embedding generation and a private stdin/stdout search worker.

The server embeds this source and launches a configured Python interpreter
directly. Neither building nor serving resolves a model name over the network.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

import numpy as np
from usearch.index import search


MAX_ROWS = 100_000
MAX_SCOPE_BYTES = 32 << 20
MAX_MANIFEST_BYTES = 64 << 20
TOKENS = 64
BATCH = 16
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
          and 0 < len(rows) <= MAX_ROWS and len({r['url'] for r in rows}) == len(rows)
          and matrix.stat().st_size == len(rows) * MODELS[model]['width'] * 2
          and checksum(matrix) == manifest['vectors'], 'invalid_generation')
    return manifest, np.memmap(matrix, mode='r', dtype='<f2', shape=(len(rows), MODELS[model]['width']))


def build(inputs, scope, models, model, output, previous=None):
    """Prepare a new immutable directory. The operator selects it separately."""
    start = time.monotonic()
    check(not output.exists(), 'output_exists')
    check(scope.stat().st_size <= MAX_SCOPE_BYTES, 'scope_too_large')
    raw = scope.read_bytes()
    policy = json.loads(raw)
    urls = set(policy['urls'])
    check(policy.keys() == {'theme', 'agents', 'urls'} and isinstance(policy['urls'], list)
          and 0 < len(urls) == len(policy['urls']) <= MAX_ROWS and policy['theme']
          and isinstance(policy['agents'], list), 'invalid_scope')
    documents = {}
    for row in inputs:
        if row['url'] not in urls:
            continue
        check(row.keys() == {'url', 'lang', 'hash', 'input', 'fingerprint'}
              and 0 < len(row['url']) <= 8192 and len(row['input']) <= 501
              and row['url'] not in documents, 'invalid_vector_input')
        documents[row['url']] = row
    check(documents, 'empty_scope')
    old, reusable = {}, {}
    if previous:
        prior, old_vectors = load(previous)
        old = {doc['url']: (n, doc) for n, doc in enumerate(prior['documents'])}
        if prior['model'] == model and prior['theme'] == policy['theme']:
            reusable = old
    encoder = Encoder(model, models)
    rows, changed = [], []
    matrix = np.empty((len(documents), MODELS[model]['width']), dtype='<f2')
    for n, url in enumerate(sorted(documents)):
        doc = dict(documents[url])
        text = doc.pop('input')
        rows.append(doc)
        if url in reusable and reusable[url][1] == doc:
            matrix[n] = old_vectors[reusable[url][0]]
        else:
            changed.append((n, text))
    for offset in range(0, len(changed), BATCH):
        numbers, texts = zip(*changed[offset:offset+BATCH])
        matrix[list(numbers)] = encoder.encode(texts)
    check(np.isfinite(matrix).all(), 'invalid_vectors')
    with TemporaryDirectory(dir=output.parent, prefix='.generation-') as tmp:
        stage = Path(tmp)
        matrix.tofile(stage / 'vectors.f16')
        report = dict(recipe=RECIPE, model=model, encoder=MODELS[model], documents=rows,
                      scope=hashlib.sha256(raw).hexdigest(), theme=policy['theme'],
                      vectors=checksum(stage / 'vectors.f16'))
        path = stage / 'manifest.json'
        path.write_text(json.dumps(report, ensure_ascii=False, separators=(',', ':')), encoding='utf-8')
        (stage / 'manifest.sha256').write_text(checksum(path))
        load(stage)
        size = sum(p.stat().st_size for p in stage.iterdir())
        stage.rename(output)
    return dict(model=model, documents=len(rows), embedded=len(changed), reused=len(rows)-len(changed),
                removed=len(old.keys()-documents.keys()), bytes=size, scope=report['scope'],
                vectors=report['vectors'], elapsed_ms=round((time.monotonic()-start)*1000, 3))


class Reader:
    def __init__(self, generation, models, model, scope_hash):
        manifest, self.matrix = load(generation)
        check(manifest['model'] == model and manifest['scope'] == scope_hash, 'different_model_or_scope')
        self.rows = manifest['documents']
        self.encoder = Encoder(model, models)

    def query(self, text):
        check(isinstance(text, str) and 0 < len(text.encode()) <= 16384, 'invalid_request')
        vector = self.encoder.encode([text], query=True)[0].astype('<f2')
        hits = search(self.matrix, vector, count=min(40, len(self.rows)), metric='cos', exact=True, threads=1)
        return [self.rows[int(key)] for key in hits.keys]


def scan(indexer, index):
    with subprocess.Popen([indexer, 'vector-inputs', '--index', index], stdout=subprocess.PIPE,
                          env={'PATH': os.defpath}, stderr=subprocess.DEVNULL) as child:
        with child.stdout as stream:
            for line in stream:
                yield json.loads(line)
    check(child.returncode == 0, 'index_read_failed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    create = commands.add_parser('build')
    create.add_argument('--index', required=True, type=Path)
    create.add_argument('--indexer', required=True, type=Path)
    create.add_argument('--scope', required=True, type=Path)
    create.add_argument('--previous', type=Path)
    query = commands.add_parser('serve')
    query.add_argument('--scope-hash', required=True)
    for command in (create, query):
        command.add_argument('--generation', required=True, type=Path)
        command.add_argument('--model', required=True, choices=MODELS)
        command.add_argument('--models', required=True, type=Path)
    args = parser.parse_args()
    if args.command == 'build':
        report = build(scan(args.indexer, args.index), args.scope, args.models, args.model,
                       args.generation, args.previous)
        print(json.dumps(report))
    else:
        reader = Reader(args.generation, args.models, args.model, args.scope_hash)
        for line in sys.stdin:
            result = reader.query(json.loads(line))
            print(json.dumps(result, ensure_ascii=False), flush=True)


if __name__ == '__main__':
    os.environ.update(OMP_NUM_THREADS='4', OPENBLAS_NUM_THREADS='1', TOKENIZERS_PARALLELISM='false',
                      HF_HUB_OFFLINE='1')
    try:
        main()
    except Exception as error:
        print(json.dumps(dict(error=type(error).__name__)), file=sys.stderr)
        raise SystemExit(1)
