"""Verify incremental vectors on a disposable copy, without touching the source."""
import argparse
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from local_vectors import build, check, checksum, load, scan


def verify(indexer, index, models, generation, scope, switch=False):
    manifest, _ = load(generation)
    check(manifest['scope'] == checksum(scope), 'scope_mismatch')
    model = manifest['model']
    n = len(manifest['documents'])
    check(n >= 3, 'requires_three_documents')
    a, b = [doc['url'] for doc in manifest['documents'][:2]]
    with TemporaryDirectory() as tmp:
        d = Path(tmp)
        clone = d / 'index'

        def run(target, *args):
            return json.loads(subprocess.check_output([indexer, *args, '--index', target]))

        def generate(name, previous):
            return build(scan(indexer, clone), scope, models, model, d / name, previous)

        run(index, 'backup', d / 'snapshot')
        run(clone, 'restore', d / 'snapshot')
        original = generate('unchanged', generation)
        check(original['reused'] == n and original['embedded'] == 0
              and original['vectors'] == manifest['vectors'], 'initial_snapshot_mismatch')
        run(clone, 'upsert-url', a, '--title', 'Temporary update', '--body', 'Temporary updated content')
        run(clone, 'delete-url', b)
        delta = generate('changed', d / 'unchanged')
        check(delta['removed'] == 1 and delta['embedded'] == 1 and delta['reused'] == n-2,
              'unexpected_incremental_counts')
        check(b not in {row['url'] for row in load(d / 'changed')[0]['documents']}, 'deleted_url_retained')
        run(clone, 'restore', d / 'snapshot')
        restored = generate('recovered', generation)
        check(restored['vectors'] == original['vectors'] and run(clone, 'verify')['ok'],
              'restored_generation_differs')
        report = dict(unchanged=original, changed=delta, restored=restored)
        if switch:
            sample = d / 'sample.json'
            subset = dict(json.loads(scope.read_text()), urls=[r['url'] for r in manifest['documents'][:3]])
            sample.write_text(json.dumps(subset))
            before = build(scan(indexer, clone), sample, models, model, d / 'sample', generation)
            other = 'bge' if model == 'e5' else 'e5'
            after = build(scan(indexer, clone), sample, models, other, d / 'switched', d / 'sample')
            check(before['reused'] == 3 and after['embedded'] == 3 and after['reused'] == 0
                  and load(d / 'switched')[0]['model'] == other, 'wrong_model_reuse')
            report['model_switch_3_docs'] = after
        return report


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('indexer', 'index', 'models', 'generation', 'scope'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--switch', action='store_true', help='rebuild three documents using the other model')
    print(json.dumps(verify(**vars(parser.parse_args())), indent=2))
