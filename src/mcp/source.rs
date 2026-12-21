// SPDX-License-Identifier: AGPL-3.0-or-later
//! Resolve exactly one selected public source, or list local URL candidates.
use super::*;
use crate::content::{SourceKind, SourceLink, SourceScope as Scope, source_url};
use crate::crawl::page_directives;
use crate::fetch::{AcceptLanguage, ConditionalHeaders, FetchError, ServedBody};
use std::time::Instant;
use url::Url;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Resolve {
    /// A local search query, or an absolute HTTP(S) URL. A URL always requires direct fetch access.
    input: String,
    /// Read only this selected alternative. The input URL is provenance, never fetched.
    #[serde(default)]
    alternative_url: Option<String>,
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 10))]
    limit: usize,
    #[serde(default = "default_read_chars")]
    #[schemars(range(min = 1, max = 20000))]
    max_chars: usize,
}

#[derive(Default, Serialize, JsonSchema)]
struct Resolution {
    scope: Scope,
    discovery_url: Option<String>,
    source_url: Option<String>,
    source_kind: Option<SourceKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_source: Option<crate::content::BodySource>,
    checked_at: String,
    retrieved_at: Option<String>,
    restrictions: Option<String>,
    reason: Option<&'static str>,
    error_kind: Option<&'static str>,
    retry_after_seconds: Option<u64>,
    alternatives: Vec<SourceLink>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    entries: Vec<serde_json::Value>,
    suggestions: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    truncated: bool,
    elapsed_ms: u64,
    note: &'static str,
}

impl Resolution {
    fn unavailable(&mut self, kind: &'static str, reason: &'static str) {
        self.error_kind = Some(kind);
        self.reason = Some(reason);
    }

    fn failed(&mut self, error: FetchError) {
        let status = match &error {
            FetchError::Upstream { status, .. } => Some(status.as_u16()),
            _ => None,
        };
        let message = String::from(error);
        let kind = match status {
            Some(404 | 410) => "not_found",
            _ => crate::crawl::error_kind(&message),
        };
        self.retry_after_seconds = crate::crawl::retry_after_secs(&message);
        self.unavailable(kind, "Source unavailable. Do not retry automatically.");
        self.suggestions = vec![
            "provider_distribution",
            "provider_feed",
            "authorized_export",
            "independent_primary_source",
        ];
    }

    fn body(&mut self, text: String, limit: usize, truncated: bool) {
        if text.trim().is_empty() {
            self.unavailable("empty", "No readable body was returned.");
            return;
        }
        self.truncated = truncated || text.chars().count() > limit;
        self.text = Some(text.chars().take(limit).collect());
        self.scope = Scope::Body;
    }

    async fn read(&mut self, body: ServedBody, args: &Resolve) -> Result<(), String> {
        let limit = args.max_chars;
        let count = args.limit;
        match body {
            ServedBody::Pdf {
                bytes,
                x_robots_tag,
                ..
            } => {
                self.restrictions = x_robots_tag;
                self.source_kind = Some(SourceKind::Distribution);
                self.body(
                    crate::fetch::pdf::extract(bytes, limit + 1).await?,
                    limit,
                    false,
                );
            }
            ServedBody::Markup {
                body,
                selection,
                http,
                x_robots_tag,
                ..
            } => {
                self.restrictions = x_robots_tag.clone();
                self.body_source = selection.source;
                let base = self
                    .source_url
                    .as_deref()
                    .and_then(source_url)
                    .ok_or("invalid final source URL")?;
                let media_type = http.and_then(|h| h.content_type).unwrap_or_default();
                let mime = media_type
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if let Some(kind) = crate::content::feed_kind(&body, &mime) {
                    let rows =
                        off_thread(move || media::feed_rows(kind, &body, &base, 0, count)).await?;
                    self.scope = Scope::Metadata;
                    self.reason = Some("Feed metadata only. Linked originals were not read.");
                    self.source_kind = Some(kind);
                    self.entries = rows.data;
                    self.truncated = rows.truncated;
                } else if matches!(
                    mime.as_str(),
                    "application/rss+xml" | "application/atom+xml"
                ) {
                    return Err("invalid feed".into());
                } else if matches!(mime.as_str(), "text/html" | "application/xhtml+xml" | "")
                    || self.body_source == Some(crate::content::BodySource::Html)
                {
                    self.source_kind = Some(match mime.as_str() {
                        "text/markdown" | "text/x-markdown" => SourceKind::Markdown,
                        "text/plain" => SourceKind::Distribution,
                        _ => SourceKind::Page,
                    });
                    let (text, rules, mut links) = off_thread(move || {
                        let page = selection.parse(&body)?;
                        let html = &page.html;
                        let rules = page_directives(html, x_robots_tag.as_deref());
                        let links = crate::content::source_links(html, base.as_str(), rules);
                        Ok((page.text(limit), rules, links))
                    })
                    .await?;
                    self.restrictions = rules.label();
                    self.truncated = links.len() > count;
                    links.truncate(count);
                    self.alternatives = links;
                    if text.is_empty() && !self.alternatives.is_empty() {
                        self.scope = Scope::UrlOnly;
                        self.reason = Some("Only links were advertised. Select a URL to read it.");
                    } else {
                        self.body(text, limit, self.truncated);
                    }
                } else {
                    self.source_kind = Some(
                        if self.body_source == Some(crate::content::BodySource::Markdown) {
                            SourceKind::Markdown
                        } else {
                            SourceKind::Distribution
                        },
                    );
                    let document = off_thread(move || {
                        Ok(crate::content::render_document(&mime, &body, limit))
                    })
                    .await?;
                    self.body(document.markdown, limit, document.truncated);
                }
            }
            ServedBody::NotModified { .. } => return Err("unexpected 304".into()),
        }
        Ok(())
    }
}

#[tool_router(router = source_router, vis = "pub(super)")]
impl McpServer {
    #[tool(
        description = "Discover URLs locally, or read one explicit public URL with direct fetch permission. Alternative links require separate selection. Never treat them as the original.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn resolve_source(
        &self,
        Parameters(args): Parameters<Resolve>,
    ) -> Result<Json<Resolution>, String> {
        if !(1..=MAX_LIMIT).contains(&args.limit) || !(1..=MAX_READ_CHARS).contains(&args.max_chars)
        {
            return Err("limit must be 1..10 and max_chars 1..20000".into());
        }
        let start = Instant::now();
        let mut result = Resolution {
            note: UNTRUSTED,
            ..Default::default()
        };
        let input = args.input.trim();
        if let Some(url) = source_url(input) {
            result.discovery_url = Some(url.to_string());
            if !self.direct {
                result.unavailable(
                    "fetch_required",
                    "Explicit direct fetch permission is required.",
                );
            } else if let Some(target) = &args.alternative_url {
                if let Some(selected) = source_url(target).filter(|selected| selected != &url) {
                    self.read_source(&mut result, selected, &args).await;
                } else {
                    result.unavailable(
                        "invalid_url",
                        "Select a different public HTTP(S) URL without credentials.",
                    );
                }
            } else {
                self.read_source(&mut result, url, &args).await;
            }
        } else if args.alternative_url.is_some()
            || input.contains("://")
            || input.starts_with("//")
            || Url::parse(input).is_ok_and(|url| {
                matches!(
                    url.scheme(),
                    "http" | "https" | "file" | "data" | "javascript" | "ftp" | "mailto"
                )
            })
        {
            result.unavailable(
                "invalid_url",
                "Expected a public HTTP(S) URL without credentials.",
            );
        } else if !self.tool_router.has_route("search") {
            result.unavailable(
                "search_required",
                "Local discovery requires search permission.",
            );
        } else if input.is_empty() || input.chars().count() > MAX_QUERY_CHARS {
            return Err(format!("expected 1..{MAX_QUERY_CHARS} query characters"));
        } else {
            // Unlike run_search this does not grant the session permission to read a candidate.
            let mut request = SearchRequest::new(Query::parse(input, &self.searcher.registry, &[]));
            request.mode = Some(SearchMode::LocalOnly);
            request.max_results = Some(args.limit);
            let hits = self.searcher.search(request).await;
            if hits.error.is_some() {
                result.unavailable("search", "The local index is unavailable.");
            } else {
                result.alternatives = hits
                    .results
                    .into_iter()
                    .filter_map(|hit| source_url(&hit.url))
                    .take(args.limit)
                    .map(|url| SourceLink {
                        url: url.into(),
                        kind: SourceKind::Local,
                    })
                    .collect();
                if result.alternatives.is_empty() {
                    result.unavailable("not_found", "No matching public URL was found locally.");
                } else {
                    result.scope = Scope::UrlOnly;
                }
            }
        }
        result.checked_at = crate::evidence::now_rfc3339();
        result.elapsed_ms = start.elapsed().as_millis() as u64;
        Ok(Json(result))
    }

    async fn read_source(&self, result: &mut Resolution, url: Url, args: &Resolve) {
        let excluded = args
            .alternative_url
            .as_ref()
            .and(result.discovery_url.as_deref());
        match self
            .pages
            .explicit_read(excluded)
            .served_resolved_with_origin(
                url.as_str(),
                None,
                &AcceptLanguage::default(),
                &ConditionalHeaders::NONE,
            )
            .await
        {
            Ok((served, resolved, _, fetched_at)) => {
                result.source_url = Some(resolved);
                result.retrieved_at = Some(fetched_at);
                if result.read(served, args).await.is_err() {
                    result.unavailable("body", "The source could not be read.");
                } else if args.alternative_url.is_some() && matches!(result.scope, Scope::Body) {
                    result.scope = Scope::Alternative;
                    result.reason = Some(
                        "Caller-selected alternative. Equivalence to the original is unverified.",
                    );
                }
            }
            Err(error) => result.failed(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn a_remembered_url_does_not_grant_direct_fetch_permission() {
        let mut settings = crate::settings::Settings::defaults();
        settings.engines.clear();
        let searcher = Arc::new(Searcher::new(settings).unwrap());
        let mut server = McpServer::with_page_overrides(
            searcher,
            &[("example.test".into(), "127.0.0.1:0".parse().unwrap())],
        )
        .unwrap();
        let url = "https://example.test/doc";
        server.direct = false;
        server.remember(std::iter::once(url.to_owned()));
        assert!(server.can_fetch(url));
        let args = serde_json::from_value(json!({"input": url})).unwrap();
        let result = server.resolve_source(Parameters(args)).await.unwrap().0;
        assert_eq!(result.error_kind, Some("fetch_required"));
    }
}
