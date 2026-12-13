# Extract rows with local selectors

Enable the optional worker for MCP `extract_rows` with the full tool set.

```sh
XYZ_EXTRACTOR_URL=http://extractor:8090 docker compose --profile extraction up --build xyzsearch extractor
```

Only XYZSearch needs access to the page. Its standard page reader fetches a URL from
the current session's search results, subject to the same public-address checks as
`read_page`. Direct URLs require `XYZ_ALLOW_FETCH=1`. The worker receives the HTML
snapshot and extraction rules over an internal Compose network. It uses Scrapling
to select rows and Crawl4AI to read the first matching child element's text per
field. No browser, LLM credentials or external extraction service is needed.

Pass these MCP tool arguments, replacing the example URL with a search result.

```json
{
  "url": "https://example.org/catalog",
  "syntax": "css",
  "selector": "table tr",
  "fields": {"name": "td:first-child", "price": "td:nth-child(2)"},
  "schema": {"properties": {"price": {"type": "string"}}}
}
```

For a list, use `"syntax": "xpath"`, `"selector": "//li"` and
`"fields": {"name": ".//a"}`. XPath field expressions must begin with
`./` or `.//` and select elements. Each row includes `values` (strings or
`null` for missing fields), `valid` (JSON Schema draft 2020-12, use `{}`
to accept any row) and `position` (1-based match number in the returned
`source_url` snapshot using the echoed `syntax` and `selector`). Use a type
constraint to reject nulls. Remote schema retrieval is disabled.

The worker returns the first 50 matches and sets `truncated` when more exist.
Requests exceeding 20 fields, 2 MB HTML, 16 KiB schema or 120,000 response
bytes fail. The worker allows two simultaneous requests and eight seconds each.

## Extract across pages using a configured LLM

MCP `extract_llm` sends the prompt, schema, final URLs and extracted Markdown
to the configured research model. Choose a trusted endpoint. To keep extraction
local, use the Compose extractor and a model already installed in Ollama.

```sh
XYZ_ALLOW_FETCH=1 XYZ_EXTRACTOR_URL=http://extractor:8090 XYZ_LLM_MODEL=qwen3:4b \
  docker compose --profile extraction --profile ai up -d --build xyzsearch extractor ollama
```

Outside Compose, run the worker as described below and configure the
`[research]` section in the server TOML. Set `enabled = true`, `base_url`,
`api_key` and `model` for an OpenAI-compatible chat endpoint. A local endpoint
that ignores credentials can use `api_key = "local"`.

Pass the same arguments to MCP or the authenticated
`POST /api/v1/tools/extract_llm` endpoint.

```json
{
  "urls": ["https://books.toscrape.com/"],
  "prompt": "Return the first three book titles and prices in GBP.",
  "schema": {
    "type": "array",
    "minItems": 3,
    "maxItems": 3,
    "items": {
      "type": "object",
      "required": ["title", "price"],
      "properties": {"title": {"type": "string"}, "price": {"type": "number"}}
    }
  }
}
```

The answer contains `data` validated against JSON Schema draft 2020-12,
`sources` copied from the final fetched URLs in input order and `truncated`
when the model saw a shortened page. Compare important facts with the sources.
Validation checks the shape and types of values. It cannot verify the facts.

- Supply one to five URLs from search results in the same MCP session, or
  enable direct access. Every URL uses the normal public-page reader.
  If any page fails, no pages are sent to the model.
- Each page supplies the URL, up to 512 title characters and up to 8,000 Markdown characters. The prompt limit is
  4,096 UTF-8 bytes, the schema limit is 16 KiB and the model output limit
  is 64 KiB. The research deadline applies to the whole request.
- Local schema references such as `#/$defs/book` are allowed. External
  references, invalid schemas, malformed JSON and invalid results fail
  the request. The worker checks the schema before any page is fetched.

## Reproduce the worker HTTP tests on Linux

```sh
cd deploy/extractor
python3.12 -m venv /tmp/xyz-extractor
/tmp/xyz-extractor/bin/pip install -r requirements.txt
/tmp/xyz-extractor/bin/python -m unittest -v
```

The Python 3.12 tests also cover nested array and object schemas. Nested markup preserved the CSS table values.
The second row retained its position with a null price and failed validation.
XPath retained an empty first list item, extracted Japanese text in the second
and flagged truncation at 50. Invalid schemas and remote references returned
HTTP 400. Oversized output returned HTTP 413. These tests use loopback HTTP with fixed HTML.

To run outside Compose, start the same interpreter with `worker.py` and set
`XYZ_EXTRACTOR_URL=http://127.0.0.1:8090` for the MCP server.

With `XYZ_ALLOW_FETCH` unset, the Rust test
`cargo test --lib extract_rows_checks_session_before_using_worker` passed.
The MCP handler rejected an unseen URL before contacting either service.

To check MCP end to end, keep the local worker running on port 8090 and
run `python3 tools/test_llm_extract.py target/debug/xyzsearch` from the
repository root. It reads two public sample pages and starts a local chat
fixture. No production model or external API key is required.
