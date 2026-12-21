"""Build an immutable local CPU embedding generation from a v4 index."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import time

if __name__ == '__main__':
    os.environ.update(OMP_NUM_THREADS='4', OPENBLAS_NUM_THREADS='1', TOKENIZERS_PARALLELISM='false',
                      HF_HUB_OFFLINE='1')
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src/mcp/vectors'))
import onnx_worker as runtime
from onnx_worker import MODELS, MAX_ROWS, RECIPE, check, checksum, load


MAX_SCOPE_BYTES = 32 << 20
BATCH = 16


def build(inputs, scope, models, model, output, previous=None):
    """Prepare a new immutable directory. The operator selects it separately."""
    start = time.monotonic()
    check(not output.exists(), 'output_exists')
    check(scope.stat().st_size <= MAX_SCOPE_BYTES, 'scope_too_large')
    raw = scope.read_bytes()
    policy = json.loads(raw)
    check(isinstance(policy, dict) and policy.keys() == {'theme', 'agents', 'urls'}
          and isinstance(policy['theme'], str) and policy['theme'].strip()
          and len(policy['theme'].encode()) <= 256 and isinstance(policy['agents'], list)
          and all(isinstance(name, str) and name.strip() for name in policy['agents'])
          and isinstance(policy['urls'], list) and 0 < len(policy['urls']) <= MAX_ROWS
          and all(isinstance(url, str) and 0 < len(url.encode()) <= 8192 for url in policy['urls']),
          'invalid_scope')
    urls = set(policy['urls'])
    check(len(urls) == len(policy['urls']), 'duplicate_scope_url')
    documents = {}
    for row in inputs:
        if row['url'] not in urls:
            continue
        check(row.keys() == {'url', 'lang', 'hash', 'input', 'fingerprint'}
              and 0 < len(row['url']) <= 8192 and len(row['input']) <= 501
              and row['url'] not in documents, 'invalid_vector_input')
        documents[row['url']] = row
    old, reusable = {}, {}
    if previous:
        prior, old_vectors = load(previous)
        old = {doc['url']: (n, doc) for n, doc in enumerate(prior['documents'])}
        if prior['model'] == model and prior['theme'] == policy['theme']:
            reusable = old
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
    if changed:
        encoder = runtime.Encoder(model, models)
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
    create.add_argument('--generation', required=True, type=Path)
    create.add_argument('--model', required=True, choices=MODELS)
    create.add_argument('--models', required=True, type=Path)
    args = parser.parse_args()
    report = build(scan(args.indexer, args.index), args.scope, args.models, args.model,
                   args.generation, args.previous)
    print(json.dumps(report))


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(json.dumps(dict(error=type(error).__name__)), file=sys.stderr)
        raise SystemExit(1)
