# AI agent examples

Three runnable examples of using `rustxng` as the retrieval layer for an agent.
All three run against a local instance and none of them needs an LLM API key:
the server does search, fetching and extraction, and the script does the rest.

| File | What it shows | Talks to |
| --- | --- | --- |
| `grounded_research_no_llm.py` | search → scrape → extract, with source URLs and retrieval times | HTTP `/search`, `/scrape`, `/extract` |
| `mcp_stdio_agent.py` | a minimal MCP client: handshake, tool list, `tools/call`, token budget | `rustxng mcp` over stdio |
| `rag_chunk_verify.py` | chunk to a token budget and verify every quote against the fetched text | `/research`, `/scrape` |

Requirements: Python 3.9 or newer and a standard library. No packages, no
`pip install`. Each script is self-contained and prints `--help`.

## Prepare an instance

```bash
cargo build --locked --bin xyzsearch
./target/debug/xyzsearch --port 29483
```

The examples default to `http://127.0.0.1:29483`; pass `--base-url` to point at
another instance. `/search?format=json` must be enabled, which it is by default.
Without an LLM, `/research` returns sources and leaves `report` empty.
Request `include_evidence=true` or `depth=2` for an evidence bundle.

## Run them

```bash
# 1. Retrieval with no model in the loop.
python3 examples/agent/grounded_research_no_llm.py \
    --query "rust async runtime" --max-sources 3 --max-chars 2000

# 2. Search and read over MCP, with a context budget.
python3 examples/agent/mcp_stdio_agent.py \
    --binary ./target/debug/xyzsearch --query "rust borrow checker" --max-tokens 400

# 3. Chunking and quote verification for a RAG answer.
python3 examples/agent/rag_chunk_verify.py \
    --url https://doc.rust-lang.org/book/ch04-00-understanding-ownership.html \
    --max-tokens 200
```

Add `--json` to the first example to get the findings as JSON. Add
`--exact-tokens` to the second to ask the server for an exact token budget
instead of the local character estimate.

## What the examples assume

- By default, `read_page` and `scrape_page` require a URL returned by a
  search in the same MCP session. `mcp_stdio_agent.py` searches before it
  reads. Setting `XYZ_ALLOW_FETCH=1` permits direct public URLs. Named
  agents also need their own `fetch` permission.
- Page text is untrusted data. Both the HTTP and MCP answers carry that notice,
  and a model-facing prompt should keep it.
- MCP output is bounded. Tool arguments such as `max_payload_chars`,
  `max_payload_bytes` and `max_payload_tokens` cap the answer, and the
  character budget in the examples is a local estimate of one token per four
  characters. Exact counting needs `tokenizer` and `max_payload_tokens`
  together; see [docs/AGENT-OUTPUT.md](../../docs/AGENT-OUTPUT.md).
- A page that cannot be fetched is reported, not raised: `/scrape` answers with
  `status: "error"` and a machine-readable `error_kind` (`robots`, `ssrf`,
  `timeout`, `upstream`, `redirect`, `body`, `fetch`, `validation`), so an
  agent can decide whether a retry is worth it.

## Typed clients instead of hand-written requests

`tools/generate_clients.py` turns [docs/openapi.yaml](../../docs/openapi.yaml)
into typed Python and TypeScript clients, so an agent integration can start from
the documented contract:

```bash
python3 tools/generate_clients.py --lang python --out clients/rustxng.py
python3 tools/generate_clients.py --lang typescript --out clients/rustxng.ts
python3 tools/generate_clients.py --lang python --check   # CI gate, writes nothing
```

The MCP surface has its own interoperability checks in
`tools/test_mcp_interop.py`; run them against a build with
`python3 tools/test_mcp_interop.py --binary ./target/debug/xyzsearch`.
