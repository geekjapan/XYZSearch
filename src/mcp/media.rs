// SPDX-License-Identifier: AGPL-3.0-or-later
mod tables;
use super::*;
use crate::content::{SourceKind, source_url};
use crate::fetch::{AcceptLanguage, ConditionalHeaders, ServedBody};
use scraper::{Html, Selector};
use serde_json::{Value, json};
use std::time::Duration;
use tables::TableRequest;
use url::Url;

const IMAGE_ERROR: &str = "invalid screenshot: expected a decodable JPEG or PNG";

async fn bounded_bytes(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "screenshot response failed")?
    {
        if bytes.len() + chunk.len() > 2_000_000 {
            return Err("screenshot response exceeds 2 MB".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

// Some deployments return a URL instead of an inline image. Never use
// Firecrawl's credentials or the configured service's network access for it.
async fn screenshot_bytes(
    image: &str,
    outgoing: &crate::settings::Outgoing,
) -> Result<Vec<u8>, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    if let Some(data) = image.strip_prefix("data:") {
        let (kind, body) = data.split_once(',').ok_or(IMAGE_ERROR)?;
        let signature: &[u8] = match kind {
            "image/png;base64" => b"\x89PNG",
            "image/jpeg;base64" => b"\xff\xd8",
            _ => return Err(IMAGE_ERROR.into()),
        };
        return STANDARD
            .decode(body)
            .ok()
            .filter(|data| data.starts_with(signature))
            .ok_or_else(|| IMAGE_ERROR.to_string());
    }
    let url = Url::parse(image).map_err(|_| IMAGE_ERROR)?;
    if !crate::fetch::is_fetchable(&url) || !url.username().is_empty() || url.password().is_some() {
        return Err(IMAGE_ERROR.into());
    }
    let (client, blocked) = crate::fetch::public_client(outgoing, &[])?;
    if blocked {
        return Err("cannot validate screenshot URL through a proxy".into());
    }
    let response = client
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| "cannot fetch screenshot image; check XYZ_SCREENSHOT_URL")?;
    bounded_bytes(response).await
}

fn image_dimensions(bytes: Vec<u8>) -> Result<(u32, u32), String> {
    // Reject truncated images even when a decoder can recover some scanlines.
    if !(bytes.ends_with(b"IEND\xaeB\x60\x82") || bytes.ends_with(b"\xff\xd9")) {
        return Err(IMAGE_ERROR.into());
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| IMAGE_ERROR)?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| IMAGE_ERROR)?;
    Ok((decoded.width(), decoded.height()))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Source {
    url: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Rows {
    url: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Suggest {
    query: String,
    #[serde(default)]
    locale: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Similar {
    url: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Items {
    source: String,
    pub(super) data: Vec<Value>,
    next_offset: Option<usize>,
    pub(super) truncated: bool,
    note: String,
}

const ROW_CAP: usize = 1000;
impl Rows {
    fn page(
        &self,
        source: String,
        rows: impl Iterator<Item = Value>,
    ) -> Result<Json<Items>, String> {
        self.try_page(source, rows.map(Ok))
    }

    fn validate(&self) -> Result<(), String> {
        if self.offset >= ROW_CAP || !(1..=50).contains(&self.limit) {
            return Err("offset must be below 1000 and limit between 1 and 50".into());
        }
        Ok(())
    }

    fn try_page(
        &self,
        source: String,
        rows: impl Iterator<Item = Result<Value, String>>,
    ) -> Result<Json<Items>, String> {
        self.validate()?;
        let mut output = Items {
            source,
            data: Vec::new(),
            next_offset: None,
            truncated: false,
            note: UNTRUSTED.into(),
        };
        let mut remaining =
            DEFAULT_PAYLOAD_BYTES.saturating_sub(serde_json::to_vec(&output).unwrap().len() + 32);
        for (position, row) in rows.enumerate() {
            let row = row?;
            if position < self.offset {
                continue;
            }
            let index = self.offset + output.data.len();
            let size = serde_json::to_vec(&row).unwrap().len() + 1;
            if output.data.len() == self.limit || index == ROW_CAP || size > remaining {
                if output.data.is_empty() {
                    return Err("single result exceeds response byte budget".into());
                }
                output.next_offset = (index < ROW_CAP).then_some(index);
                output.truncated = true;
                break;
            }
            remaining -= size;
            output.data.push(row);
        }
        Ok(Json(output))
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Feed {
    channel: Option<Channel>,
    #[serde(rename = "entry")]
    entries: Vec<Entry>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Channel {
    #[serde(rename = "item")]
    items: Vec<Entry>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Entry {
    title: String,
    #[serde(rename = "link")]
    links: Vec<Link>,
    #[serde(rename = "pubDate", alias = "published")]
    published: String,
    updated: String,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Link {
    #[serde(rename = "@href", alias = "$text")]
    href: String,
    #[serde(rename = "@rel")]
    rel: String,
}

#[derive(Serialize, JsonSchema)]
struct FeedPage {
    #[serde(flatten)]
    rows: Items,
    scope: &'static str,
    discovery_url: String,
    source_url: String,
    source_kind: SourceKind,
    retrieved_at: String,
    restrictions: Option<String>,
}

pub(super) fn feed_rows(
    kind: SourceKind,
    body: &str,
    base: &Url,
    offset: usize,
    limit: usize,
) -> Result<Items, String> {
    let data = if matches!(kind, SourceKind::JsonFeed) {
        let feed: Value = serde_json::from_str(body).map_err(|_| "invalid JSON Feed")?;
        let items = feed
            .get("items")
            .and_then(Value::as_array)
            .ok_or("invalid JSON Feed")?;
        items
            .iter()
            .take(ROW_CAP + 1)
            .map(|item| {
                let url = item.get("url").and_then(Value::as_str).and_then(source_url);
                json!({
                    "title": item["title"].as_str().unwrap_or_default(),
                    "url": url.as_ref().map(Url::as_str),
                    "published": item["date_published"].as_str().unwrap_or_default(),
                    "updated": item["date_modified"].as_str().unwrap_or_default(),
                })
            })
            .collect()
    } else {
        feed_entries(body, base)?
    };
    let args = Rows {
        url: base.to_string(),
        offset,
        limit,
    };
    args.page(base.to_string(), data.into_iter())
        .map(|rows| rows.0)
}

pub(super) fn feed_entries(xml: &str, base: &Url) -> Result<Vec<Value>, String> {
    let feed: Feed = quick_xml::de::from_str(xml).map_err(|_| "invalid RSS or Atom XML")?;
    let entries = feed.channel.map(|c| c.items).unwrap_or(feed.entries);
    Ok(entries
        .into_iter()
        .take(ROW_CAP + 1)
        .map(|entry| {
            let url = entry
                .links
                .iter()
                .find(|link| {
                    matches!(link.rel.as_str(), "" | "alternate") && !link.href.trim().is_empty()
                })
                .and_then(|link| base.join(link.href.trim()).ok())
                .and_then(|url| source_url(url.as_str()));
            json!({
                "title":entry.title,
                "url":url.as_ref().map(Url::as_str),
                "published":entry.published,
                "updated":entry.updated
            })
        })
        .collect())
}

impl McpServer {
    fn media_permission(&self, url: &str) -> Result<(), String> {
        if !self.can_fetch(url) {
            return Err("search for this URL first or enable direct fetch".into());
        }
        if url.len() > 4096
            || !Url::parse(url).is_ok_and(|u| {
                crate::fetch::is_fetchable(&u) && u.username().is_empty() && u.password().is_none()
            })
        {
            return Err("expected a public HTTP(S) URL without credentials".into());
        }
        Ok(())
    }
    async fn media_body(&self, url: &str) -> Result<(String, Url), String> {
        self.media_permission(url)?;
        let (body, resolved) = self
            .pages
            .raw_resolved(url, &AcceptLanguage::default())
            .await?;
        Ok((
            body,
            Url::parse(&resolved).map_err(|_| "invalid final URL")?,
        ))
    }
}

#[tool_router(router=media_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Return RSS, Atom or JSON Feed metadata with the actual feed URL and retrieval time. Linked articles are not read.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_feed(&self, Parameters(a): Parameters<Rows>) -> Result<Json<FeedPage>, String> {
        self.media_permission(&a.url)?;
        let (served, resolved, _, retrieved_at) = self
            .pages
            .explicit_read(None)
            .served_resolved_with_origin(
                &a.url,
                None,
                &AcceptLanguage::default(),
                &ConditionalHeaders::NONE,
            )
            .await?;
        let ServedBody::Markup {
            body,
            http,
            x_robots_tag,
            ..
        } = served
        else {
            return Err("Expected a public feed".into());
        };
        let base = source_url(&resolved).ok_or("invalid final feed URL")?;
        let mime = http.and_then(|h| h.content_type).unwrap_or_default();
        let (source_kind, rows) = off_thread(move || {
            let mime = mime
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let kind = crate::content::feed_kind(&body, &mime)
                .ok_or("Expected an RSS, Atom or JSON Feed")?;
            Ok((kind, feed_rows(kind, &body, &base, a.offset, a.limit)?))
        })
        .await?;
        Ok(Json(FeedPage {
            rows,
            scope: "metadata",
            discovery_url: a.url,
            source_url: resolved,
            source_kind,
            retrieved_at,
            restrictions: x_robots_tag,
        }))
    }

    #[tool(
        description = "Read locations and last modification dates from a sitemap XML URL or index.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_sitemap(&self, Parameters(a): Parameters<Rows>) -> Result<Json<Items>, String> {
        let (xml, base) = self.media_body(&a.url).await?;
        let (index, urls) = crate::crawl::sitemap_locations(xml.as_bytes(), ROW_CAP + 1)?;
        a.page(
            base.to_string(),
            urls.into_iter()
                .map(|u| json!({"url":u.url,"lastmod":u.lastmod,"is_sitemap":index})),
        )
    }

    #[tool(
        description = "Return one-hop same-origin links as directed edges from this page.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_site_graph(&self, Parameters(a): Parameters<Rows>) -> Result<Json<Items>, String> {
        let (body, base) = self.media_body(&a.url).await?;
        let links =
            crate::crawl::page_links_limited(&Html::parse_document(&body), &base, ROW_CAP + 1);
        a.page(
            base.to_string(),
            links
                .into_iter()
                .map(|url| json!({"from":base.as_str(),"to":url})),
        )
    }

    #[tool(
        description = "Read table rows (default), cells with typed values and spans, or explicit chart series. Use the zero-based index to select one table or chart in detailed formats. Unknown values are null.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn extract_tables(
        &self,
        Parameters(a): Parameters<TableRequest>,
    ) -> Result<Json<Items>, String> {
        self.media_permission(&a.url)?;
        a.validate()?;
        let (served, resolved, _) = self
            .pages
            .served_resolved(
                &a.url,
                &AcceptLanguage::default(),
                &ConditionalHeaders::NONE,
            )
            .await?;
        let ServedBody::Markup {
            body, selection, ..
        } = served
        else {
            return Err("the page is not markup".into());
        };
        crate::content::run_parser(move || {
            let page = selection.parse(&body)?;
            a.extract(&page.html, resolved)
        })
        .await?
    }

    #[tool(
        description = "Read HTML list items in document order.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn extract_lists(&self, Parameters(a): Parameters<Rows>) -> Result<Json<Items>, String> {
        let (body, base) = self.media_body(&a.url).await?;
        let doc = Html::parse_document(&body);
        let items = Selector::parse("ul > li, ol > li").unwrap();
        a.page(
            base.to_string(),
            doc.select(&items)
                .map(|el| json!(crate::content::normalise(&el.text().collect::<String>()))),
        )
    }

    #[tool(
        description = "Return valid JSON-LD structured data blocks in document order.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn extract_schema(&self, Parameters(a): Parameters<Rows>) -> Result<Json<Items>, String> {
        let (body, base) = self.media_body(&a.url).await?;
        let doc = Html::parse_document(&body);
        let blocks = Selector::parse("script[type='application/ld+json']").unwrap();
        a.page(
            base.to_string(),
            doc.select(&blocks)
                .filter_map(|el| serde_json::from_str(&el.inner_html()).ok()),
        )
    }

    #[tool(
        description = "Extract readable main content with character pagination and optional relevant passages.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn extract_content(
        &self,
        args: Parameters<ReadPageArgs>,
    ) -> Result<Json<ReadPageOutput>, String> {
        self.read_page(args).await
    }

    #[tool(
        description = "Fetch readable text again, bypassing the session page cache.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn refresh_page(
        &self,
        args: Parameters<ReadPageArgs>,
    ) -> Result<Json<ReadPageOutput>, String> {
        let mut fresh = self.clone();
        fresh.pages = Arc::new((*self.pages).clone().with_cache_ttl(Duration::ZERO));
        fresh.read_page(args).await
    }

    #[tool(
        description = "Read text from a PDF URL using Poppler. Offset counts Unicode characters.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn read_pdf(
        &self,
        Parameters(a): Parameters<ReadPageArgs>,
    ) -> Result<Json<ReadPageOutput>, String> {
        self.media_permission(&a.url)?;
        if a.offset >= MAX_PAGE_CHARS
            || !(1..=MAX_READ_CHARS).contains(&a.max_chars)
            || !(256..=MAX_PAYLOAD_CHARS).contains(&a.max_payload_chars)
            || !(512..=MAX_PAYLOAD_BYTES).contains(&a.max_payload_bytes)
        {
            return Err("invalid PDF offset or payload bounds".into());
        }
        check_query_length(&a.query)?;
        let budget = TokenBudget::parse(&a.tokenizer, a.max_payload_tokens)?;
        let (body, url, _, fetched_at) = self
            .pages
            .served_resolved_with_origin(
                &a.url,
                None,
                &AcceptLanguage::parse(&a.accept_language)?,
                &ConditionalHeaders::NONE,
            )
            .await?;
        let ServedBody::Pdf { bytes, .. } = body else {
            return Err("expected a PDF".into());
        };
        let mut text = crate::fetch::pdf::extract(bytes, MAX_PAGE_CHARS + 1).await?;
        let end = (a.offset + a.max_chars).min(MAX_PAGE_CHARS);
        off_thread(move || {
            let cutoff = text.char_indices().nth(MAX_PAGE_CHARS);
            if let Some((byte, _)) = cutoff {
                text.truncate(byte);
            }
            let page = crate::fetch::PageContent {
                text: text.into(),
                source_truncated: cutoff.is_some(),
                fetched_at: Some(fetched_at),
                ..Default::default()
            };
            read_page_output(ReadPageArgs { url, ..a }, &page, end, budget)
        })
        .await
        .map(Json)
    }

    #[tool(
        description = "Find similar pages by searching for words from the source title. The title may be sent to external engines unless mode is local.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn find_similar(
        &self,
        Parameters(a): Parameters<Similar>,
    ) -> Result<Json<SearchOutput>, String> {
        let (body, base) = self.media_body(&a.url).await?;
        let title = crate::content::page_title(&Html::parse_document(&body))
            .ok_or("source has no title")?;
        let query: String = title
            .chars()
            .take(256)
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect();
        let args = serde_json::from_value(
            json!({"query":query,"mode":a.mode,"offset":a.offset,"limit":a.limit}),
        )
        .map_err(|e| e.to_string())?;
        let mut output = self.run_search(args).await?;
        output
            .results
            .retain(|item| item.url != a.url && item.url != base.as_str());
        Ok(Json(output))
    }

    #[tool(
        description = "Get query suggestions from the configured autocomplete providers.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_suggest(
        &self,
        Parameters(a): Parameters<Suggest>,
    ) -> Result<Json<Items>, String> {
        if a.query.trim().is_empty()
            || a.query.chars().count() > 256
            || a.locale.len() > 32
            || !(1..=10).contains(&a.limit)
        {
            return Err(
                "expected query of 1–256 characters, locale up to 32 bytes, limit 1–10".into(),
            );
        }
        let settings = &self.searcher.settings;
        let lookup = async {
            if self.searcher.is_local_only() {
                return ("", Vec::new());
            }
            for backend in settings
                .search
                .autocomplete
                .split(',')
                .map(str::trim)
                .filter(|b| crate::autocomplete::BACKENDS.contains(b))
            {
                let values = crate::autocomplete::suggest(
                    &self.searcher.network,
                    settings,
                    backend,
                    &a.query,
                    &a.locale,
                )
                .await;
                if !values.is_empty() {
                    return (backend, values);
                }
            }
            ("", Vec::new())
        };
        let (provider, values) = tokio::time::timeout(Duration::from_secs(5), lookup)
            .await
            .map_err(|_| "autocomplete timed out")?;
        Ok(Json(Items {
            source: provider.into(),
            truncated: values.len() > a.limit,
            next_offset: None,
            note: UNTRUSTED.into(),
            data: values
                .into_iter()
                .take(a.limit)
                .map(|v| json!(truncate_chars(&v, 256).0))
                .collect(),
        }))
    }

    #[tool(
        description = "Get a validated JPEG or PNG from the configured screenshot service or Firecrawl.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_screenshot(
        &self,
        Parameters(a): Parameters<Source>,
    ) -> Result<Json<Items>, String> {
        self.media_permission(&a.url)?;
        let capture = std::env::var("XYZ_SCREENSHOT_URL")
            .ok()
            .filter(|v| !v.is_empty());
        let using_capture = capture.is_some();
        let (endpoint, token) = match capture {
            Some(endpoint) => (endpoint, None),
            None => (
                std::env::var("FIRECRAWL_URL")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .ok_or("set XYZ_SCREENSHOT_URL or FIRECRAWL_URL to enable screenshots")?,
                std::env::var("FIRECRAWL_API_KEY").ok(),
            ),
        };
        let (_, base) = self.media_body(&a.url).await?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(25))
            .build()
            .map_err(|_| "cannot build screenshot client")?;
        let endpoint = format!("{}/v2/scrape", endpoint.trim_end_matches('/'));
        let policy = self.pages.browser_policy(base.as_str(), false).await?;
        let mut params = json!({
            "url":base.as_str(), "formats":["screenshot"],
            "skipTlsVerification":false,"maxAge":0,"timeout":20000
        });
        if using_capture {
            params["robotsPolicy"] = policy;
        }
        let mut request = client.post(endpoint).json(&params);
        if !using_capture {
            request = request.header("x-xyzsearch-firecrawl", "1");
        }
        if let Some(key) = token {
            request = request.bearer_auth(key)
        }
        let response = request.send().await.map_err(
            |_| "screenshot service connection failed; check XYZ_SCREENSHOT_URL or FIRECRAWL_URL",
        )?;
        if !response.status().is_success() {
            return Err(format!(
                "screenshot service returned {}; check endpoint and permissions",
                response.status()
            ));
        }
        let bytes = bounded_bytes(response).await?;
        let reply: Value =
            serde_json::from_slice(&bytes).map_err(|_| "invalid screenshot service JSON")?;
        let image = reply.pointer("/data/screenshot").and_then(Value::as_str)
            .filter(|s| !s.is_empty() && reply["success"] == true)
            .ok_or("screenshot unavailable or unsupported; configure XYZ_SCREENSHOT_URL with the capture service")?;
        let bytes = screenshot_bytes(image, &self.searcher.settings.outgoing).await?;
        static DECODERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let permit = DECODERS
            .try_acquire()
            .map_err(|_| "screenshot decoders busy")?;
        let (width, height) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            image_dimensions(bytes)
        })
        .await
        .map_err(|_| IMAGE_ERROR)??;
        Ok(Json(Items {
            source: base.to_string(),
            data: vec![json!({"screenshot":image,"width":width,"height":height})],
            truncated: false,
            next_offset: None,
            note: UNTRUSTED.into(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rss_and_atom_sources() {
        let base = Url::parse("https://example.org/feed").unwrap();
        for xml in [
            "<rss><channel><item><link>/post</link></item></channel></rss>",
            r#"<feed><entry><link href="/post"/></entry></feed>"#,
        ] {
            let data = feed_entries(xml, &base).unwrap();
            assert_eq!(data[0]["url"], "https://example.org/post");
        }
    }
    #[test]
    fn continuation_and_budget() {
        let args = Rows {
            url: "https://example.org".into(),
            offset: 1,
            limit: 2,
        };
        let output = args
            .page(args.url.clone(), (0..4).map(|i| json!(i)))
            .unwrap()
            .0;
        assert_eq!(output.data, vec![json!(1), json!(2)]);
        assert_eq!(output.next_offset, Some(3));
        assert!(
            args.page(
                args.url.clone(),
                (0..2).map(|_| json!("a".repeat(DEFAULT_PAYLOAD_BYTES)))
            )
            .is_err()
        );
    }

    async fn call(
        client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
        name: &'static str,
        args: Value,
    ) -> Value {
        let reply = client
            .call_tool(
                rmcp::model::CallToolRequestParams::new(name)
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_ne!(reply.is_error, Some(true), "{name}: {reply:?}");
        reply.structured_content.unwrap()
    }

    async fn connect(server: McpServer) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
        let (tx, rx) = tokio::io::duplex(65536);
        tokio::spawn(async move {
            let _ = server.serve(tx).await.unwrap().waiting().await;
        });
        ().serve(rx).await.unwrap()
    }

    #[tokio::test]
    async fn statistics_keep_existing_rows_and_only_report_verifiable_values() {
        use axum::{Router, response::Html, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/statistics",
            get(|| async { Html(include_str!("media/statistics.html")) }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let searcher = Searcher::new(crate::settings::Settings::defaults()).unwrap();
        let mut server =
            McpServer::with_page_overrides(Arc::new(searcher), &[("example.com".into(), addr)])
                .unwrap();
        server.tool_router = McpServer::profile_router("full").unwrap();
        let url = format!("http://example.com:{}/statistics", addr.port());
        server.remember(std::iter::once(url.clone()));
        let client = connect(server).await;
        let old = call(&client, "extract_tables", json!({"url":url,"limit":50})).await;
        assert_eq!(
            old,
            json!({"source":url,"note":UNTRUSTED,"next_offset":null,"truncated":false,
            "data":[["地域","2025","ID","Date"],["売上 (円)","増減率"],["東京","1,250","4.8%","123","2025-02-28"],["","—","007","03/04/05"],["Revenue","Code","Date"],["$41.20","8123","2025-02-29"]]})
        );
        let details = call(
            &client,
            "extract_tables",
            json!({"url":url,"format":"cells","limit":4}),
        )
        .await;
        assert_eq!(details["next_offset"], 4);
        let rows = &details["data"];
        assert_eq!(rows[0]["cells"][0]["rowspan"], 2);
        assert_eq!(rows[0]["cells"][1]["colspan"], 2);
        assert_eq!(rows[2]["caption"], "国別の売上");
        let cells = &rows[2]["cells"];
        assert_eq!(cells[1]["headers"], json!(["2025", "売上 (円)"]));
        assert_eq!(cells[1]["raw"], "1,250");
        assert_eq!(cells[1]["value"], 1250.0);
        assert_eq!(cells[1]["unit"], "円");
        assert_eq!(cells[2]["value"], 4.8);
        assert_eq!(cells[2]["unit"], "%");
        assert_eq!(cells[3]["kind"], "text");
        assert_eq!(cells[4]["kind"], "date");
        assert_eq!(rows[3]["row_headers"], json!(["東京"]));
        assert_eq!(rows[3]["cells"][0]["column"], 1);
        for (index, kind) in ["missing", "missing", "text", "text"].iter().enumerate() {
            assert_eq!(rows[3]["cells"][index]["kind"], *kind);
            assert!(rows[3]["cells"][index]["value"].is_null());
        }
        let next = call(
            &client,
            "extract_tables",
            json!({"url":url,"format":"cells","index":1,"offset":1}),
        )
        .await;
        assert_eq!(next["data"][0]["table_index"], 1);
        assert_eq!(next["data"][0]["cells"][0]["unit"], "$");
        assert_eq!(next["data"][0]["cells"][1]["kind"], "text");
        assert_eq!(next["data"][0]["cells"][2]["kind"], "text");
        let chart = call(
            &client,
            "extract_tables",
            json!({"url":url,"format":"series","limit":10}),
        )
        .await;
        assert_eq!(chart["source"], url);
        let points = chart["data"].as_array().unwrap();
        assert_eq!(points.len(), 4, "{points:?}");
        assert_eq!(points[0]["series"], "東京");
        assert_eq!(points[0]["x_axis"], "Year");
        assert_eq!(points[0]["y_axis"], "売上");
        assert_eq!(points[0]["value"], 1250.0);
        assert_eq!(points[1]["y_axis"], "成長率");
        assert_eq!(points[1]["value"], -1.2);
        assert_eq!(points[1]["unit"], "%");
        assert_eq!(points[1]["location"], "svg[0]/point[1]/@data-value");
        assert_eq!(points[2]["title"], "Image only");
        assert_eq!(points[2]["kind"], "image");
        assert!(points[2]["value"].is_null());
        assert_eq!(points[3]["value"], 15.0);
        assert_eq!(points[3]["legend"], "Region");
        assert_eq!(points[3]["unit"], "people");
        assert_eq!(points[3]["series"], "Tokyo");
        assert_eq!(points[3]["location"], "vega_lite[0]#/data/values/0/n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn screenshot_uses_the_resolved_source_and_returns_the_service_result() {
        static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        use axum::{
            Router,
            response::{Html, Redirect},
            routing::{get, post},
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let capture = move |headers: axum::http::HeaderMap,
                            axum::Json(request): axum::Json<Value>| async move {
            assert!(!headers.contains_key("authorization"));
            assert_eq!(
                request["url"],
                format!("http://example.com:{}/final", addr.port())
            );
            assert_eq!(request["formats"], json!(["screenshot"]));
            assert_eq!(request["robotsPolicy"]["rules"], json!([]));
            let data = match CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => {
                    json!({"warning":"The engine used does not support the following features: screenshot"})
                }
                1 => json!({"screenshot":"data:image/jpeg;base64,/9j/AA=="}),
                2 => json!({"screenshot":"http://127.0.0.1/private"}),
                _ => {
                    json!({"screenshot":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAAD0lEQVR4nGP4z8DA8J8BAAf/Af8Bf4mnAAAAAElFTkSuQmCC"})
                }
            };
            axum::Json(json!({"success":true,"data":data}))
        };
        let app = Router::new()
            .route("/original", get(|| async { Redirect::temporary("/final") }))
            .route("/final", get(|| async { Html("<h1>Test page</h1>") }))
            .route("/v2/scrape", post(capture));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let worker = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "mcp::media::tests::screenshot_worker",
            ])
            .env("XYZ_SCREENSHOT_TEST_ADDR", addr.to_string())
            .env("XYZ_SCREENSHOT_URL", format!("http://{addr}"))
            .env("FIRECRAWL_API_KEY", "private-fixture")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&worker.stdout);
        assert!(
            worker.status.success() && stdout.contains("1 passed"),
            "{stdout} {}",
            String::from_utf8_lossy(&worker.stderr)
        );
    }

    #[tokio::test]
    #[ignore = "run by screenshot_uses_the_resolved_source_and_returns_the_service_result with isolated environment"]
    async fn screenshot_worker() {
        let addr: std::net::SocketAddr = std::env::var("XYZ_SCREENSHOT_TEST_ADDR")
            .unwrap()
            .parse()
            .unwrap();
        assert!(addr.ip().is_loopback());
        let searcher = Searcher::new(crate::settings::Settings::defaults()).unwrap();
        let mut server =
            McpServer::with_page_overrides(Arc::new(searcher), &[("example.com".into(), addr)])
                .unwrap();
        server.tool_router = McpServer::profile_router("full").unwrap();
        let url = format!("http://example.com:{}/original", addr.port());
        server.remember(std::iter::once(url.clone()));
        let client = connect(server).await;
        for message in [
            "XYZ_SCREENSHOT_URL",
            "invalid screenshot",
            "invalid screenshot",
        ] {
            let reply = client
                .call_tool(
                    rmcp::model::CallToolRequestParams::new("get_screenshot")
                        .with_arguments(json!({"url":url}).as_object().unwrap().clone()),
                )
                .await
                .unwrap();
            assert_eq!(reply.is_error, Some(true), "{reply:?}");
            assert!(
                format!("{:?}", reply.content).contains(message),
                "{reply:?}"
            );
        }
        let result = call(&client, "get_screenshot", json!({"url":url})).await;
        assert_eq!(
            result["source"],
            format!("http://example.com:{}/final", addr.port())
        );
        assert_eq!(result["data"][0]["width"], 2);
        assert_eq!(result["data"][0]["height"], 1);
        assert!(
            result["data"][0]["screenshot"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
    }

    #[tokio::test]
    async fn public_tools_paginate_and_preserve_sources() {
        use axum::{
            Router,
            response::{Html, Redirect},
            routing::get,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://example.com:{}", addr.port());
        let app = Router::new()
            .route("/page", get(|| async {
                Html("<title>Doc</title><ul><li>first</li><li>second</li></ul>")
            }))
            .route("/feed", get(|| async { Redirect::temporary("/updates/feed.xml") }))
            .route("/updates/feed.xml", get(|| async {
                let feed = "<rss><channel><item><link>first</link></item><item><link>second</link></item></channel></rss>";
                ([("Content-Type", "application/rss+xml")], feed)
            }))
            .route("/sitemap.xml", get(|| async {
                let xml = "<urlset><url><loc>https://example.org/first</loc></url><url><loc>https://example.org/second</loc></url></urlset>";
                ([("Content-Type", "application/xml")], xml)
            }))
            .route("/document.pdf", get(|| async {
                let pdf = include_bytes!("../../tests/fixtures/japanese.pdf");
                ([("Content-Type", "application/pdf")], pdf.as_slice())
            }))
            .route("/engine/{category}", get(|axum::extract::Path(category): axum::extract::Path<String>| async move {
                axum::Json(json!([
                    {"title":"Rust One","url":format!("https://example.org/{category}/first")},
                    {"title":"Rust Two","url":format!("https://example.org/{category}/second")}
                ]))
            }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut settings = crate::settings::Settings::defaults();
        settings.search.local_index_path.clear();
        settings.search.wikipedia_index_path.clear();
        settings.engines = ["images", "videos", "map", "general"]
            .into_iter()
            .map(|category| {
                let mut engine = crate::settings::EngineConfig::new(
                    category,
                    "json_engine",
                    category,
                    &[category],
                );
                engine.search_url = Some(format!("http://{addr}/engine/{category}?q={{query}}"));
                for key in ["title", "url"] {
                    engine
                        .extra
                        .insert(format!("{key}_query"), toml::Value::String(key.into()));
                }
                engine
            })
            .collect();
        settings.search.autocomplete.clear();
        let searcher = Searcher::new(settings).unwrap();
        let mut server =
            McpServer::with_page_overrides(Arc::new(searcher), &[("example.com".into(), addr)])
                .unwrap();
        server.tool_router = McpServer::profile_router("full").unwrap();
        server.remember(
            ["page", "feed", "sitemap.xml", "document.pdf"]
                .into_iter()
                .map(|path| format!("{origin}/{path}")),
        );
        let client = connect(server).await;
        let tools = client.list_all_tools().await.unwrap();
        for name in [
            "search_suggest",
            "get_screenshot",
            "get_metadata",
            "map_site",
            "search_site",
            "extract_lists",
            "get_feed",
            "get_sitemap",
            "read_pdf",
            "search_images",
            "search_videos",
            "search_maps",
        ] {
            assert!(tools.iter().any(|tool| tool.name == name), "{name}");
        }
        for (offset, expected) in ["first", "second"].into_iter().enumerate() {
            for (name, path, source, value) in [
                ("extract_lists", "page", "page", json!(expected)),
                (
                    "get_feed",
                    "feed",
                    "updates/feed.xml",
                    json!(format!("{origin}/updates/{expected}")),
                ),
                (
                    "get_sitemap",
                    "sitemap.xml",
                    "sitemap.xml",
                    json!(format!("https://example.org/{expected}")),
                ),
            ] {
                let result = call(
                    &client,
                    name,
                    json!({"url":format!("{origin}/{path}"),"offset":offset,"limit":1}),
                )
                .await;
                assert_eq!(result["source"], format!("{origin}/{source}"));
                let row = &result["data"][0];
                assert_eq!(row.get("url").unwrap_or(row), &value, "{name}");
                assert_eq!(
                    result["next_offset"],
                    if offset == 0 { json!(1) } else { Value::Null }
                );
            }
        }
        for (tool, category) in [
            ("search_images", "images"),
            ("search_videos", "videos"),
            ("search_maps", "map"),
            ("search_site", "general"),
        ] {
            let mut sources = Vec::new();
            for offset in 0..2 {
                let args = json!({
                    "query": "Rust", "include_domains": ["example.org"],
                    "offset": offset, "limit": 1, "mode": "external"
                });
                let output = call(&client, tool, args).await;
                assert_eq!(
                    output["results"].as_array().unwrap().len(),
                    1,
                    "{tool}: {output}"
                );
                let hit = &output["results"][0];
                assert_eq!(hit["engines"], json!([category]), "{output}");
                sources.push(hit["url"].as_str().unwrap().to_string());
                assert_eq!(
                    output["next_offset"],
                    if offset == 0 { json!(1) } else { Value::Null }
                );
            }
            sources.sort();
            assert_eq!(
                sources,
                [
                    format!("https://example.org/{category}/first"),
                    format!("https://example.org/{category}/second")
                ]
            );
        }
        let pdf = format!("{origin}/document.pdf");
        for (offset, expected) in [(0, "日本語"), (3, "の政策")] {
            let result = call(
                &client,
                "read_pdf",
                json!({"url":pdf,"offset":offset,"max_chars":3}),
            )
            .await;
            assert_eq!(result["url"], pdf);
            assert_eq!(result["text"], expected);
            assert_eq!(result["next_offset"], offset + 3);
        }
        let page = format!("{origin}/page");
        let meta = call(&client, "get_metadata", json!({"url":page})).await;
        assert_eq!(meta["url"], page, "{meta}");
        assert_eq!(meta["title"], "Doc");
        assert!(meta["markdown"].is_null());
        let suggestions = call(&client, "search_suggest", json!({"query":"Rust"})).await;
        assert_eq!(suggestions["data"], json!([]));
    }
}
