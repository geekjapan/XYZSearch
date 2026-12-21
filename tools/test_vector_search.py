"""Offline scope and failure tests against the shipped server and a fake child."""
import json
from pathlib import Path
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory

from compare_firecrawl import request
from eval_vectors import server


AGENTS = """
[[mcp.agents]]
name="accepted"
token="accepted-key"
tools=["semantic_search"]
[[mcp.agents]]
name="other"
token="other-key"
tools=["semantic_search"]
[[mcp.agents]]
name="missing"
token="missing-key"
tools=["search"]
"""

# The test double only receives the private stdio protocol. No Python
# embedding dependencies, model downloads or HTTP embeddings are used here.
CHILD = '''#!/usr/bin/python3
import json, os, sys, time
from pathlib import Path
assert 'XYZ_MCP_TOKEN' not in os.environ and 'XYZ_JOB_DIR' not in os.environ
directory = Path(sys.argv[sys.argv.index('--generation')+1])
for line in sys.stdin:
    with (directory/'calls').open('a') as f:
        print(os.getpid(),file=f)
    if (directory/'slow').exists():
        time.sleep(15)
    if (directory/'broken').exists():
        print('invalid',flush=True)
    else:
        print((directory/'manifest.json').read_text(),flush=True)
'''


def test(binary):
    indexer = binary.with_name('rustxng-index')
    with TemporaryDirectory() as tmp:
        d = Path(tmp)
        index = d / 'index'
        a, b, c = ['https://manual.example/' + code for code in 'abc']

        def command(*args):
            return subprocess.check_output([indexer, *args, '--index', index])

        for url, title in [(a, 'guide'), (b, 'help'), (c, 'guide')]:
            command('upsert-url', url, '--title', title, '--body', title)
        docs = [json.loads(line) for line in command('vector-inputs').splitlines()]
        for row in docs:
            del row['input']
            row['similarity'] = 0.95
        (d / 'manifest.json').write_text(json.dumps(sorted(docs, key=lambda h: h['url'], reverse=True)))
        python = d / 'fake'
        python.write_text(CHILD)
        python.chmod(stat.S_IRWXU)
        scope = d / 'scope'
        # Both the first local result window and a multi-host cap used to be
        # applied before permission filtering. The only eligible article is
        # weaker than every denied title match and has no dense candidate.
        authorized = 'https://manual.example/authorized'
        command('upsert-url', authorized, '--title', 'permitted',
                '--body', 'scopeboundary hostboundary')
        for number in range(24):
            command('upsert-url', f'https://rank{number}.example/denied',
                    '--title', f'scopeboundary {number}', '--body', 'scopeboundary')
        for number in range(4):
            command('upsert-url', f'https://manual.example/denied/{number}',
                    '--title', f'hostboundary {number}', '--body', 'hostboundary')
        command('upsert-url', 'https://another.example/denied',
                '--title', 'hostboundary different host', '--body', 'hostboundary')
        scope.write_text(json.dumps(dict(theme='docs', agents=['accepted'], urls=[a, b, authorized])))
        options = dict(XYZ_VECTOR_GENERATION=tmp, XYZ_VECTOR_PYTHON=str(python),
                       XYZ_VECTOR_MODELS=tmp, XYZ_VECTOR_MODEL='e5', XYZ_VECTOR_SCOPE=str(scope))

        def query(key='accepted-key', **changes):
            body = dict(dict(query='guide', mode='local', theme='docs'), **changes)
            return request(endpoint, key, '/api/v1/tools/semantic_search', body, 10)

        with server(binary, index, options, AGENTS) as (endpoint, _, _):
            status, result = query()
            assert status == 200 and 'Missing local embedding model' in result['warning']
            assert [hit['url'] for hit in result['results']] == [a]
            for word in ['scopeboundary', 'hostboundary']:
                for keywords_only in (True, False):
                    status, result = query(query=word, keywords_only=keywords_only)
                    assert status == 200 and result['ranking'] == 'keyword', result
                    assert [hit['url'] for hit in result['results']] == [authorized], (word, result)

        (d / 'e5').mkdir()
        for name in ('model.onnx', 'tokenizer.json'):
            (d / 'e5' / name).touch()
        with server(binary, index, options, AGENTS) as (endpoint, _, _):
            assert query('other-key')[0] != 200 and query('missing-key')[0] != 200
            assert query(theme='other')[0] != 200 and query(mode='external')[0] != 200
            assert not (d / 'calls').exists()
            result = query()[1]
            assert not result['warning'] and result['ranking'] == 'e5_rrf'
            assert [hit['url'] for hit in result['results']] == [a, b]
            assert len(query(keywords_only=True)[1]['results']) == 1
            for problem, warning in [('slow', 'deadline'), ('broken', 'Invalid')]:
                (d / problem).touch()
                result = query(timeout_ms=100)[1]
                assert warning in result['warning'] and [hit['url'] for hit in result['results']] == [a]
                (d / problem).unlink()
                assert query()[1]['ranking'] == 'e5_rrf'
            command('delete-url', b)
            assert [hit['url'] for hit in query()[1]['results']] == [a]
            assert len(set((d / 'calls').read_text().splitlines())) == 3
        print('Verified local vector scope, current URLs, timeout, child isolation and restart')


if __name__ == '__main__':
    test(Path(sys.argv[1]).resolve())
