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

## Offline check

Run `cargo test --lib local_crawl_quality`. The offline test passed. The fixture uses two pages with
identical titles and bodies. With one incoming link, the result follows the
link from B to A across a recrawl. With equal links, the first result for
`Rust` is A and the first for `検索` is B. A appears on the second page for
`検索`. After the linking page becomes noindex, a new modification date puts
B first for `Rust`. This checks ordering on controlled examples without an
embedding endpoint. It does not measure relevance on a real corpus.
