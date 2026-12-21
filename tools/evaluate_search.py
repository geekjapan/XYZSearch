"""Measure URL ranks for public technical documentation."""
import argparse
from http.client import HTTPException
import json
import os
import time
from urllib.parse import unquote, urlsplit

from compare_firecrawl import origin, request

# A trailing slash includes the directory itself and its descendants.
TARGETS = {
    'ja': {
        'docs.python.org/ja/3/tutorial/': [
            'Python チュートリアル',
            'Python 3 公式チュートリアル 日本語',
            'Python 入門 ドキュメント',
            'Python インタプリタの使い方',
            'Python のデータ構造を学ぶ',
        ],
        'rust-lang.org/ja/': [
            'Rust プログラミング言語',
            'Rust 公式サイト 日本語',
            'Rust を始めるには',
            'Rust の特徴と用途',
            'Rust のパフォーマンスと信頼性',
        ],
        'developer.mozilla.org/ja/docs/Web/JavaScript/Guide/': [
            'JavaScript ガイド',
            'MDN JavaScript 入門',
            'JavaScript の文法と型',
            'JavaScript でループを書くには',
            'JavaScript 関数の使い方 MDN',
        ],
        'ja.wikipedia.org/wiki/情報検索': [
            '情報検索 Wikipedia',
            '情報検索とは',
            '情報検索の歴史',
            '文書検索 適合率と再現率',
            '情報検索モデルの種類',
        ],
    },
    'en': {
        'docs.python.org/3/tutorial/': [
            'Python tutorial',
            'official Python 3 tutorial',
            'learn Python from the documentation',
            'how to use the Python interpreter',
            'Python data structures tutorial',
        ],
        'doc.rust-lang.org/book/': [
            'The Rust Programming Language',
            'Rust book',
            'official Rust programming book online',
            'getting started with Rust programming',
            'Rust book understanding ownership',
        ],
        'developer.mozilla.org/en-US/docs/Web/JavaScript/Guide/': [
            'JavaScript Guide',
            'MDN introduction to JavaScript',
            'JavaScript grammar and types',
            'how to write loops in JavaScript',
            'JavaScript functions guide MDN',
        ],
        'en.wikipedia.org/wiki/Information_retrieval': [
            'Information retrieval Wikipedia',
            'what is information retrieval',
            'history of information retrieval systems',
            'precision and recall in document retrieval',
            'types of information retrieval models',
        ],
    },
}

PYTHON_QUERIES = (
    ('library/json.html', 'JSON エンコーダーとデコーダー', 'JSON encoder and decoder'),
    ('library/pathlib.html', 'pathlib ファイルシステムのパス', 'pathlib filesystem paths'),
    ('library/asyncio.html', 'asyncio 非同期 I/O', 'asyncio asynchronous I/O'),
    ('library/logging.html', 'logging ログ記録', 'Python logging facility'),
    ('library/sqlite3.html', 'sqlite3 データベース', 'SQLite database interface'),
    ('library/datetime.html', 'datetime 日付と時刻', 'datetime date and time'),
    ('library/re.html', 're 正規表現', 'regular expression operations'),
    ('library/argparse.html', 'argparse コマンドライン引数', 'argparse command line arguments'),
    ('library/csv.html', 'CSV ファイルの読み書き', 'CSV file reading and writing'),
    ('library/typing.html', 'typing 型ヒント', 'typing type hints'),
    ('library/unittest.html', 'unittest ユニットテスト', 'unittest unit testing framework'),
    ('library/urllib.request.html', 'urllib.request URL を開く', 'urllib.request opening URLs'),
    ('library/subprocess.html', 'subprocess サブプロセス', 'subprocess management'),
    ('library/venv.html', 'venv 仮想環境', 'venv virtual environments'),
    ('library/threading.html', 'threading スレッド', 'threading thread based parallelism'),
    ('library/zipfile.html', 'zipfile ZIP アーカイブ', 'zipfile ZIP archives'),
    ('library/math.html', 'math 数学関数', 'math mathematical functions'),
    ('library/collections.html', 'collections コンテナ', 'collections container datatypes'),
    ('library/time.html', 'time 時刻 変換', 'time access and conversions'),
    ('library/os.html', 'os オペレーティングシステム', 'os operating system interfaces'),
)
PYTHON_TARGETS = {
    'ja': {'docs.python.org/ja/3/' + path: [ja] for path, ja, _ in PYTHON_QUERIES},
    'en': {'docs.python.org/3/' + path: [en] for path, _, en in PYTHON_QUERIES},
}
MIXED_MODULES = ('json', 'asyncio', 'pathlib', 'sqlite3', 'zipfile',
                 'datetime', 'unittest', 'typing', 'argparse', 'threading')
MIXED_TARGETS = {
    'mixed': {(f'docs.python.org/ja/3/library/{module}.html',
               f'docs.python.org/3/library/{module}.html'): [module] for module in MIXED_MODULES}
}


def matches(url, target):
    parsed = urlsplit(url)
    host = parsed.netloc.lower().removesuffix(':443')
    if host == 'www.rust-lang.org':
        host = 'rust-lang.org'
    path = unquote(parsed.path).rstrip('/')
    if parsed.scheme != 'https' or '..' in path.split('/'):
        return False
    source = host + path
    return (source + '/').startswith(target) if target.endswith('/') else source == target


def valid_url(url):
    if not isinstance(url, str) or any(ch.isspace() or ord(ch) < 32 for ch in url):
        return False
    parsed = urlsplit(url)
    return (parsed.scheme in ('http', 'https') and parsed.hostname
            and parsed.port != 0 and parsed.username is None)


def probe(server, key, body, target):
    try:
        status, reply = request(server, key, '/v2/search', body, 45)
        if not key and 'fallbackUsed' in reply:
            return dict(aborted='baseline appears to route to XYZSearch')
        if key and reply.get('fallbackUsed') is True:
            return dict(aborted='candidate reported fallbackUsed=true')
        if status != 200:
            return dict(error=f'HTTP {status}')
        if reply.get('success') is not True:
            return dict(error='unsuccessful')
        # Self-hosted Firecrawl 2.11.162 omits the web array for zero hits.
        data = reply['data']
        web = [] if not key and data == {} else data['web']
        if not isinstance(web, list):
            return dict(error='invalid results')
        urls = [hit['url'] for hit in web[:body['limit']]]
        if not all(map(valid_url, urls)):
            return dict(error='invalid URL')
        if key and reply.get('fallbackUsed') is not False:
            return dict(success=True, error='local search unconfirmed')

        def rank(expected):
            return next((i for i, url in enumerate(urls, 1) if matches(url, expected)), 0)

        if isinstance(target, tuple):
            ja, en = map(rank, target)
            return dict(success=True, rank=max(ja, en) if ja and en else 0, ja=ja, en=en)
        return dict(success=True, rank=rank(target))
    except (OSError, HTTPException, ValueError, KeyError, TypeError, RecursionError) as error:
        return dict(error=type(error).__name__)


def main():
    suites = {'default': TARGETS, 'python': PYTHON_TARGETS, 'mixed': MIXED_TARGETS}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--suite', choices=suites, default='default',
                        help='original pages, localized Python manuals, or both editions in one response')
    parser.add_argument('--candidate', type=origin, required=True)
    parser.add_argument('--baseline', type=origin, help='anonymous Firecrawl origin, may use external search')
    args = parser.parse_args()
    if args.baseline and args.baseline.netloc.lower() == args.candidate.netloc.lower():
        parser.error('specify different origins')
    token = os.getenv('XYZ_MCP_TOKEN')
    if not token:
        parser.error('set XYZ_MCP_TOKEN')

    report = {'candidate': {}}
    if args.baseline:
        report.update(baseline={}, meets_baseline={})
    valid = True
    wait = False
    for lang, targets in suites[args.suite].items():
        limit = 10 if lang == 'mixed' else 5
        metric = f'hits_at_{limit}'
        rows = {'candidate': []}
        if args.baseline:
            rows['baseline'] = []
        for target, queries in targets.items():
            for query in queries:
                body = dict(query=query, limit=limit)
                if lang != 'mixed':
                    body.update(lang=lang, country={'ja': 'JP', 'en': 'US'}[lang])
                row = probe(args.candidate, token, dict(body, mode='local'), target)
                rows['candidate'].append(row)
                if 'aborted' in row:
                    print(json.dumps(dict(row, lang=lang, position=len(rows['candidate']))))
                    return 1
                if args.baseline:
                    if wait:
                        time.sleep(2)
                    wait = True
                    old = probe(args.baseline, None, body, target)
                    if 'aborted' in old:
                        print(json.dumps(dict(old, lang=lang, position=len(rows['candidate']))))
                        return 1
                    rows['baseline'].append(old)
        complete = True
        for name, values in rows.items():
            ranks = [row.get('rank') for row in values]
            errors = {i: row['error'] for i, row in enumerate(values, 1) if 'error' in row}
            summary = dict(total=len(values), success=sum('success' in row for row in values),
                           ranks=ranks, errors=errors)
            summary[metric] = sum(map(bool, ranks))
            if lang == 'mixed':
                for edition in ('ja', 'en'):
                    summary[edition + '_ranks'] = [row.get(edition) for row in values]
            report[name][lang] = summary
            complete &= not errors
        report['candidate'][lang]['local'] = sum('rank' in row for row in rows['candidate'])
        valid &= complete
        if args.baseline:
            parity = report['candidate'][lang][metric] >= report['baseline'][lang][metric]
            report['meets_baseline'][lang] = parity if complete else None
            valid &= parity
    print(json.dumps(report, indent=2))
    return 0 if valid else 1


if __name__ == '__main__':
    raise SystemExit(main())
