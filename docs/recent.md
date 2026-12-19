# Recent research over MCP

Start the server with `XYZ_TOOLS=full xyzsearch mcp`. The five tools share a dated evidence report so you can inspect the URLs behind each count.

| Tool | Field to read |
| --- | --- |
| `research_sources` | `start`, `end`, and each article's URL, title, snippet, and source metrics |
| `compare_sources` | `comparison` gives article counts and totals for each available metric by source |
| `get_timeline` | `timeline` lists unique articles in ascending date order |
| `get_trends` | `trends` counts unique articles by UTC date in the sample |
| `verify_claim` | `verification.exact_mentions` lists URLs with case-insensitive matches in the returned titles or snippets |

For local research, pass `{"query":"Rust release"}`. The default window includes today and the previous 29 UTC days. Set `days` to 1 through 365. You can also set `language` for configured engines. For a claim, pass the claim as `query`. A match yields `needs_review`. No match yields `insufficient_evidence`. Read the linked sources to assess the claim.

## External sources

To send the query to selected providers, use explicit external mode. A server with `--profile clean` or `search.mode = "local_only"` skips online providers, including social APIs, and reports `external_disabled`. The research tools also skip the configured LLM on these servers.

```json
{
  "query": "Rust release",
  "mode": "external",
  "days": 7,
  "sources": ["web", "news", "github", "hackernews"]
}
```

These four sources are the default for external mode. Web and news use enabled engines in the general and news categories. GitHub and Hacker News use their configured engines separately. The local and external modes use separate source lists.

Optional providers require explicit selection in `sources` and credentials in the server environment. Each adapter requests the provider's search API directly. Credentials stay out of tool arguments and responses.

| Source | Server variable | Available metrics |
| --- | --- | --- |
| `reddit` | `XYZ_REDDIT_TOKEN` OAuth access token | Score and comments |
| `youtube` | `XYZ_YOUTUBE_API_KEY` | Search returns no engagement counts |
| `x` | `XYZ_X_BEARER_TOKEN` | Likes, replies as comments, and reposts |

## Coverage and limitations

Each source contributes up to ten search hits before date filtering. GitHub dates represent repository updates. Hacker News dates represent submissions. URL matching ignores tracking parameters and fragments. Shared articles count once in the timeline, on the earliest observed date, and once per contributing source in the comparison. Metrics retain their native units. Missing metrics are unknown.

Each comparison records `undated_excluded`, `outside_window`, and a warning when applicable. Warnings include `not_configured`, `missing_credentials`, `authentication_or_access_denied`, and `no_dated_evidence`. X uses recent search and reports `recent_window_only` for windows over seven days. An empty date bucket means no observations in this sample. Fewer than two observed dates sets `insufficient_period` to true.

## Local verification

Run `cargo test --locked --lib mcp::recent`. The in-memory MCP client called all five tools against a loopback forum fixture. Each call returned two distinct articles across two dates, excluded an old and an undated result, and reported the unconfigured GitHub engine. The default request selected only the local index. Social provider tests use saved JSON examples. Live authenticated calls remain unverified.
