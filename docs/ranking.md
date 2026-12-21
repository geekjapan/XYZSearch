# Local crawl ranking

Indexed MCP crawl jobs write one JSON file per source URL in
`<search.local_index_path>/link-graph/`. A recrawl replaces that source's
outgoing links. A removal deletes the source. Treat this directory as private
index data. It includes URLs, anchor labels and timestamps.

Local search reranks the first 128 BM25 matches before pagination. This keeps
domain filters and lexical matching intact. The three boosts add up to at most
45% of the original score.

* PageRank contributes up to 15% for above-average authority. The graph uses
  distinct followable links between recorded URLs, excludes self-links and
  redistributes dangling mass uniformly. It runs 20 iterations at damping 0.85.
* Incoming anchor labels contribute up to 20% by the fraction of query words
  they contain. Only simple absolute links in the extracted Markdown can supply
  labels. Links outside the extracted text still count for PageRank.
* Freshness adds 10% today and 5% after 30 days. Search uses the first valid
  nonfuture date from modification metadata, publication metadata and the
  Last-Modified header. Missing dates add nothing.

Each open index caches its graph until a crawl changes the revision. Its first
search after a change reads the whole graph into memory. Large active crawls
can slow that search. Missing or unreadable graph data leaves BM25 active.
Graph updates follow the index commit, so an interrupted job can leave the
graph one update behind until retry.

For plain, multiword Japanese queries on v4, 入門 gives extra weight to
チュートリアル and インタプリタ to インタープリタ. These optional terms have a
weight of 0.5 and cannot qualify a document on their own. Quoted phrases,
operators and single terms keep the original matching rules. The query
sent to external providers is unchanged.

## Offline check

Run `cargo test --lib local_crawl_quality`. The offline test passed. The fixture uses two pages with
identical titles and bodies. With one incoming link, the result follows the
link from B to A across a recrawl. With equal links, the first result for
`Rust` is A and the first for `検索` is B. A appears on the second page for
`検索`. After the linking page becomes noindex, a new modification date puts
B first for `Rust`. This checks ordering on controlled examples without an
embedding endpoint. It does not measure relevance on a real corpus.

## Japanese queries and the bilingual fixture

A query term containing hiragana also goes through the offline
`tiniestsegmenter` word segmenter. The searcher splits at a small list of
common particles, retaining adjacent parts of a compound noun. It looks up
each group in the existing character bigram fields. All groups must match
to earn the extra BM25 score with weight 3. For example, `東京の天気` can
match `東京 天気予報` even without the particle. The original bigram query
still participates. There is no index migration, dictionary download, or
change to English-only queries.

This is query segmentation with a particle list. It does not assign parts
of speech or recover dictionary forms. If the split leaves fewer than two
groups or any group is shorter than two characters, the searcher uses the
original term alone. The dependency's notices are in
[`SEGMENTER_LICENSES.txt`](../src/localindex/SEGMENTER_LICENSES.txt).

Run `cargo test --locked --test quality_ja` to build a 12-document index,
reopen it and check the expected first URL for each of eight queries. Four
queries include Japanese and four are in English. The fixture includes
similar titles for different cities and multiple uses of the word Rust.
On this fixture the original bigram search ranked the expected URL first
for 1/4 Japanese queries and 4/4 English queries. With the particle grouping,
both scores were 4/4. The weight was tuned on these examples, so this check
measures regression on those examples only.

## 活用形を含む検索

Rust 単体版では任意で MeCab と UTF-8 版 IPAdic をインストールし、サーバー起動時に `XYZ_MECAB_BIN=/usr/bin/mecab` を指定できます。Docker イメージでは標準で有効です。検索語に平仮名があるとき、ローカルの MeCab に標準入力で語を渡し、動詞と形容詞の辞書形も検索します。例えば「走った」から「走る」を検索できます。元の検索語も残します。これは検索時の展開なので再索引は不要です。辞書形での検索から、本文にある全ての活用形を探せるわけではありません。

解析対象の入力が 4096 バイト以上のときや、起動失敗、500 ms 超過時は標準の分かち書きを使います。実行ファイルは管理者が信頼する絶対パスを指定してください。`XYZ_MECAB_BIN=/usr/bin/mecab python3 tools/test_restore.py target/debug/xyzsearch` で、復元前後の検索と埋め込みサービス障害時の全文検索を検証できます。

日英の自然文や複数資料を含む順位と根拠の基準は[拡張評価](evaluation.md)を参照。
