# Recent research over MCP

Start a research client with `xyzsearch mcp --tools research`. Call `get_capabilities` with `{}` before sending a query. It reads local configuration and this session's tool list. It makes no provider requests.

| Route | How to request it | Evidence |
| --- | --- | --- |
| Local index | `search` with `mode: "local"` | Indexed links and search snippets |
| General web | `search` with `mode: "external"` | Links and search snippets from enabled engines |
| Domain filter | Add `include_domains: ["x.com", "twitter.com"]` to either search | Matching links only. A `site:` query alone does not enforce the filter |
| [Public feed](#public-feeds) | Select `feed` and supply `feed_urls` in external mode | Feed metadata and permitted excerpts, with links to the feed and the referenced item |
| Official API | Use a research tool with `mode: "external"` and explicit provider names in `sources` | Only the returned public data, subject to provider limits |

A social link from general search establishes URL discovery only. An account, channel, or site homepage does not establish a post or video. No search route automatically switches to an official API.

## Permissions

`get_capabilities.tools` lists the permitted tools. `discovery` reports access to general and domain-filtered search and whether external search is enabled. Each entry in `providers` reports whether credentials are configured, the effective permission (`available` and `reason`), usage, and search limits. Availability does not verify tokens or check remaining credit.

The `research` and `full` tool profiles include the five tools below. The default `essential` profile excludes them. For a custom profile, select the tool names in `XYZ_CUSTOM_TOOLS`. Named HTTP agents need the tool in their own `tools` list and provider approval in `providers`, for example `providers = ["reddit"]`. Both lists are restricted by server permissions. The provider list defaults to empty. Anonymous HTTP sessions cannot use official APIs.

| Tool | Field to read |
| --- | --- |
| `research_sources` | Requested `start` and `end`, citations and source metrics |
| `compare_sources` | `comparison` for counts, coverage and outcomes by source |
| `get_timeline` | `timeline` in ascending date order |
| `get_trends` | `trends` for distinct sampled articles per UTC day |
| `verify_claim` | `verification.exact_mentions` for case-insensitive matches in evidence. A social URL or YouTube description alone cannot verify a claim |

Pass `{"query":"Rust release"}` for local research. The default window includes today and the previous 29 UTC days. Set `days` to 1 through 365. A claim match yields `needs_review`. No match yields `insufficient_evidence`. Neither verdict establishes truth.

## External sources

```json
{
  "query": "Rust release",
  "mode": "external",
  "days": 7,
  "sources": ["web", "news", "github", "hackernews"]
}
```

These four sources are the defaults for external mode. Web and news use enabled engines in their respective categories. GitHub dates represent repository updates. Hacker News dates represent submissions. A local request with external sources is rejected. A clean or local-only server reports `external_disabled`.

Each official API requires explicit selection in `sources`, server credentials, and an administrator's approval flag. The flags default to 0, including in Compose. Deployments that already have credentials must set the relevant flag to 1 after approval. Keep credentials and identifying headers in the server environment.

| Source | Approval flag | Credentials and conditions |
| --- | --- | --- |
| `x` | `XYZ_ALLOW_X` | `XYZ_X_BEARER_TOKEN` and a budget for [pay-per-use reads](https://docs.x.com/x-api/getting-started/pricing). [Recent search](https://docs.x.com/x-api/posts/search/introduction) covers at most seven days |
| `reddit` | `XYZ_ALLOW_REDDIT` | [Prior approval](https://support.reddithelp.com/hc/en-us/articles/42728983564564-Responsible-Builder-Policy), a registered OAuth token in `XYZ_REDDIT_TOKEN` and an accurate `XYZ_REDDIT_USER_AGENT` in [Reddit's required format](https://support.reddithelp.com/hc/en-us/articles/16160319875092-Reddit-Data-API-Wiki) `platform:app-id:version (by /u/contact)` |
| `youtube` | `XYZ_ALLOW_YOUTUBE` | `XYZ_YOUTUBE_API_KEY`. The [default search.list quota](https://developers.google.com/youtube/v3/determine_quota_cost) is 100 calls per day in a separate bucket. Each page costs one call. Check the project's actual limits |

## Public feeds

Use a publisher-provided feed that you have permission to read. `get_capabilities.discovery.feed` requires external search, a direct page reader, `XYZ_ALLOW_FETCH=1`, a research tool and either `resolve_source` or `get_feed`. Named agents also need `fetch = true` and the corresponding tools. This source stays off by default, even for a previously seen URL.

```json
{
  "query": "Rust",
  "mode": "external",
  "sources": ["feed"],
  "feed_urls": ["https://example.org/releases.xml"],
  "days": 7
}
```

Supply one to four public URLs. Search terms are matched locally against the feed titles and permitted excerpts. Adding `web` or other sources also sends the query to the selected engines. No article URL, pagination link, embedded URL or cross-origin redirect is followed by the feed reader.

Use `timeline[].url` for the linked item and `timeline[].feed_sources[].source_url` when citing feed evidence. Publication and update dates belong to the feed entry. An RSS 1.0 bookmark may be newer than its target. `feed_summary` and `feed_metadata` do not establish the linked article's content. `verify_claim` excludes these from exact mentions. Inspect `comparison.feed.feeds` for retrieval details and `comparison.feed.omitted_by_limit` for matches beyond the ten-item sample. See [feed sources, limits and measurements](public-feeds.md).

## X post lookup

Use `lookup` with one explicit source and external mode for a known public ID. The server validates supported hosts and IDs locally. It removes duplicate IDs before sending a request. The API tools reject a standalone URL in `query` and require `lookup` instead. A known-ID lookup ignores `days`. Its `effective_start` and `effective_end` are null, and the observed dates include older items. Only `verify_claim` takes a `query` alongside `lookup`. That claim stays local.

```json
{
  "mode": "external",
  "sources": ["x"],
  "lookup": ["8123", "https://twitter.com/sample/status/8123"]
}
```

This example uses one [post lookup](https://docs.x.com/x-api/posts/get-post-by-id) for a single distinct ID. With `query` instead of `lookup`, X uses [recent search](https://docs.x.com/x-api/posts/search-recent-posts). It never switches to full-archive search. Both routes use the administrator's budget. `comparison.x.usage` reports `pay_per_use`. The request count cannot tell you how many credits the returned posts and expanded users cost. Set a spending limit in the [X Developer Console](https://docs.x.com/x-api/getting-started/pricing) before enabling either route.

An X search result's `social.kind` distinguishes a site, account, post or other link. Both x.com and twitter.com variants of a post share one ID. General search never requests an embed. [oEmbed](https://docs.x.com/x-for-websites/oembed-api) HTML is for display only.

For API posts, `timeline[].title` holds the supplied text without rewriting. `details` carries the post ID, timestamp and available author attribution. Follow [X's display requirements](https://docs.x.com/developer-terms/display-requirements) for branding, unmodified text, linked author, timestamp and interactions. Where those requirements cannot be met, present the source link alone. `private`, `deleted`, and `access_denied` require distinct provider signals. `not_found` alone cannot establish why the post disappeared.

## Reddit posts and comments

[Post search](https://www.reddit.com/dev/api/#GET_search) requires explicit Reddit approval. Search never requests the linked page or comments. Set `reddit_pages: 2` to allow one continuation when Reddit supplies a cursor and the rate limit allows it. Each page contains up to ten hits. A second-page failure keeps the first sample and reports the reason. Use `lookup` with one distinct ID, a `t3_` fullname, or a public post URL for [post metadata and text](https://www.reddit.com/dev/api/#GET_api_info). An external link stays in `details.outbound_url`. Only Reddit's own post text can supply the post snippet.

```json
{
  "mode": "external",
  "sources": ["reddit"],
  "lookup": ["ab123"],
  "comments": true
}
```

`comments: true` selects the [thread endpoint](https://www.reddit.com/dev/api/#GET_comments_{article}) in place of post lookup. The server reads up to 20 comments across three levels in one request. `details.comment_count` is Reddit's reported count. Read `details.comments.retrieved`, `items`, `deleted`, and `has_more` for the actual sample. Each item includes a direct citation and a bounded body. Replies to deleted comments retain their depth and have a null `parent_id`. Other replies include their parent fullname. The server never follows a `more` link automatically.

Reddit data stays in this tool response. XYZSearch neither indexes the response nor forwards it to its configured research LLM. It skips material marked deleted or removed. Enable this provider only for clients and data uses covered by [Reddit's terms](https://redditinc.com/policies/data-api-terms). Clients are responsible for their own storage, deletion, display, and any further transfer to a model. [Remove deleted content and related identifiers](https://support.reddithelp.com/hc/en-us/articles/16160319875092-Reddit-Data-API-Wiki).

## YouTube videos

A general search recognizes video links in watch, youtu.be and Shorts form. Each validated 11-character video ID has one case-sensitive identity. A link with `social.evidence: "url_only"` provides no evidence about what happens in the video.

With YouTube enabled, a keyword `query` requests one [search.list](https://developers.google.com/youtube/v3/docs/search/list) page. The server never follows its page token or looks up each hit. Use `lookup` with up to ten IDs or URLs to batch distinct IDs into one [videos.list](https://developers.google.com/youtube/v3/docs/videos/list) request.

```json
{
  "mode": "external",
  "sources": ["youtube"],
  "lookup": ["AbcDef12-_3", "https://youtu.be/AbcDef12-_3"]
}
```

Both operations return `provider_metadata`. Check `details.missing_fields` for omissions and `undated_videos` for results without a usable date. `comparison.youtube.unavailable` identifies failed IDs. A provider may omit an inaccessible ID. This gives `not_found` unless the API explicitly signals `private` or `deleted`. When a full description contains [chapter timestamps](https://support.google.com/youtube/answer/9884579?hl=en), `details.chapters` links up to 50 titles to those positions.

[YouTube's developer policies](https://developers.google.com/youtube/terms/developer-policies) restrict aggregating data across channels. Read statistics on each video under `details.statistics`. The server excludes YouTube API results from engagement totals and daily trends. It does not store video responses or caption tracks. Use the OAuth account's data only within its granted scope and user consent. Clients must follow the policies for display, retention, deletion and further use.

### Authorized captions

For a single distinct ID, add `"caption_language": "ja"` only when the OAuth account can edit that video's captions. Set `XYZ_ALLOW_YOUTUBE_CAPTIONS=1` and supply `XYZ_YOUTUBE_OAUTH_TOKEN` with the [required scope and editing rights](https://developers.google.com/youtube/v3/docs/captions/download). A named agent also needs `youtube_captions = true` alongside `providers = ["youtube"]`. Check `get_capabilities.providers.youtube.captions`. A missing permission or credential blocks the entire request before any API call.

For a successfully retrieved video, the server calls [captions.list](https://developers.google.com/youtube/v3/docs/captions/list) and selects one available, non-draft track with the exact language tag. Standard captions take priority over automatic ones. The server downloads that track once in SRT format without translation. Read up to 20 cues of up to 500 characters each under `details.captions.cues`. Each includes millisecond bounds and a link to its starting second. `verify_claim` checks only returned caption text for YouTube and links to the first matching cue. An exact match still requires review.

`no_captions`, `caption_language_unavailable`, `access_denied` and `quota_exceeded` preserve available video metadata. [Estimated quota usage](https://developers.google.com/youtube/v3/determine_quota_cost) appears in `comparison.youtube.estimated_quota_units`. A video batch costs 1 unit. Listing captions adds 50 units and downloading one track adds 200. `search.list` uses its separate quota. Estimates describe requested operations and cannot measure remaining quota.

## Coverage and outcomes

`comparison.<source>.articles` counts the distinct dated sample, never the total number of posts. A shared URL counts once per source and once in the timeline on its earliest observed date. Read `timeline[].source_dates` to distinguish the date supplied by a web engine from the publication date returned by the official API. A later API match supplies the citation and content without moving the first observation. Metrics retain their native units. Missing metrics are unknown. Fewer than two observed dates sets `insufficient_period` to true.

- `effective_start` and `effective_end` give the applied UTC date filter on a successful search. A 30-day request to X uses seven UTC dates and reports `recent_window_only`.
- `observed_start` and `observed_end` cover the dated sample actually returned. `outside_window` and `undated_excluded` count excluded results. Unobserved dates have unknown activity.
- `pages`, `page_limit`, and `has_more` describe the sample. Each API search requests one page of up to ten hits by default. No retries or redirects occur. `requests` counts attempted API calls, with 0 for blocked or local calls and null for shared engine searches. `elapsed_ms` measures collection for that source. The API deadline is eight seconds per source.
- `status` is `ok`, `empty`, `partial`, or `error`. A successful empty response differs from a blocked or failed call. Read `warning` for `missing_credentials`, `invalid_user_agent`, `approval_required`, `access_denied`, `authentication_failed`, `external_disabled`, `quota_exceeded`, `rate_limited`, `timeout`, or another source-specific reason. Raw provider diagnostics are withheld.

## Verification

See [the two-account MCP checks](access-verification.md) for reproduction steps, request counts, timings and the separate opt-in public sample.

Run `cargo test --locked --lib mcp::recent` for MCP tool discovery, access checks, and loopback HTTP fixtures. Live authenticated and billable requests remain unverified.

To inspect coverage without contacting any provider, open [research-report.html](../tools/research-report.html) locally in a browser and paste the JSON returned by a recent research tool. The viewer accepts the MCP envelope or its structured content. It renders only the period, fixed source names, sampled counts, page limits, timing and status. It discards the input after use. The offline viewer has no network access or browser storage.
