// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod comparison;
mod provenance;
pub(super) use provenance::Ledger;
use provenance::Recheck;

pub(super) fn direct_fetch() -> bool {
    std::env::var("XYZ_ALLOW_FETCH").as_deref() == Ok("1")
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("properties" = json!({})))]
struct Empty {}

#[derive(Serialize, JsonSchema)]
struct Capabilities {
    discovery: recent::Discovery,
    providers: BTreeMap<crate::settings::ResearchProvider, recent::Capability>,
    tools: Vec<String>,
    direct_fetch: bool,
    index_write: bool,
    modes: Vec<String>,
    renderer: bool,
    research_llm: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MapArgs {
    /// An ordinary site map, or the seed for propose=true.
    pub(super) url: Option<String>,
    /// Propose candidates for this saved theme instead of a URL.
    pub(super) theme: Option<String>,
    /// Return candidate provenance, relevance and exclusions without indexing.
    #[serde(default)]
    propose: bool,
    /// Optional topical words for URL proposals.
    #[serde(default)]
    pub(super) keywords: Vec<String>,
    /// 0..10 pages and listings. Zero uses no direct fetches.
    pub(super) max_fetches: Option<usize>,
    #[serde(flatten)]
    pub(super) discovery: crate::extract::Discovery,
    #[serde(default = "default_map_limit")]
    pub(super) limit: usize,
}
fn default_map_limit() -> usize {
    100
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Multi {
    /// Up to five queries.
    queries: Vec<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    mode: String,
}

#[derive(Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
struct Projection {
    #[serde(rename = "type")]
    kind: String,
    /// Only matching named properties will be returned. Missing fields are omitted.
    properties: BTreeMap<String, Value>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExtractArgs {
    url: String,
    #[serde(default)]
    schema: Projection,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Workflow {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    language: String,
    /// markdown, text, records or evidence (exact blocks with recheck IDs).
    #[serde(default)]
    format: String,
    #[serde(default)]
    schema: Projection,
    #[serde(default)]
    tokenizer: String,
    #[serde(default)]
    max_payload_tokens: usize,
    #[serde(default = "default_payload_chars")]
    max_payload_chars: usize,
    #[serde(default = "default_payload_bytes")]
    max_payload_bytes: usize,
    #[serde(default)]
    offset: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Research {
    question: String,
    #[serde(default = "default_queries")]
    max_queries: usize,
    #[serde(default = "default_sources")]
    max_sources: usize,
    /// Calendar days of published sources; 0 includes undated material.
    #[serde(default)]
    days: u32,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    language: String,
    /// report (if LLM configured) or evidence.
    #[serde(default)]
    output: String,
}
fn default_queries() -> usize {
    3
}
fn default_sources() -> usize {
    10
}

#[derive(Serialize, JsonSchema)]
struct Evidence {
    data: Vec<Value>,
    fallback_used: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    search_network: Option<bool>,
    next_offset: Option<usize>,
    truncated: bool,
    note: String,
}

impl Evidence {
    fn new(data: Vec<Value>) -> Self {
        Self {
            data,
            fallback_used: false,
            fallback_reason: None,
            search_network: None,
            next_offset: None,
            truncated: false,
            note: UNTRUSTED.into(),
        }
    }

    fn bound(
        &mut self,
        offset: usize,
        budget: TokenBudget,
        chars: usize,
        bytes: usize,
    ) -> Result<(), String> {
        while !budget.fits(self, chars, bytes)? {
            self.truncated = true;
            if self.data.len() <= 1 {
                return Err("increase response budget to fit a complete source".into());
            }
            self.data.pop();
            self.next_offset = Some(offset + self.data.len());
        }
        Ok(())
    }
}

impl McpServer {
    pub(super) fn profile_router(profile: &str) -> Result<ToolRouter<Self>, String> {
        let mut router = Self::tool_router()
            + Self::agent_router()
            + Self::browser_router()
            + Self::web_agent_router()
            + Self::document_router()
            + Self::monitor_router()
            + Self::job_router()
            + Self::theme_router()
            + Self::media_router()
            + Self::extraction_router()
            + Self::firecrawl_router()
            + Self::recent_router()
            + Self::source_router()
            + Self::vector_router();
        for tool in router.list_all() {
            let name = tool.name.as_ref();
            let include = match profile {
                "full" => true,
                "crawler" | "research" if name == "search_firecrawl" => false,
                "essential" => matches!(
                    name,
                    "search"
                        | "read_page"
                        | "scrape_page"
                        | "search_and_read"
                        | "get_evidence"
                        | "deep_research"
                        | "research"
                        | "get_job_status"
                        | "get_job_results"
                ),
                "search" => {
                    name == "semantic_search"
                        || name.starts_with("search")
                        || matches!(
                            name,
                            "read_page"
                                | "get_evidence"
                                | "resolve_source"
                                | "multi_search"
                                | "find_similar"
                                | "search_suggest"
                        )
                }
                "crawler" => {
                    name.contains("crawl")
                        || matches!(
                            name,
                            "get_feed"
                                | "get_sitemap"
                                | "get_site_graph"
                                | "refresh_page"
                                | "read_pdf"
                                | "parse_document"
                                | "get_screenshot"
                                | "browser_create"
                                | "interact"
                                | "browser_close"
                        )
                        || name.contains("scrape")
                        || name.contains("job")
                        || matches!(name, "get_links" | "get_metadata" | "read_passages")
                        || name.starts_with("extract")
                        || matches!(
                            name,
                            "map_site" | "extract" | "read_page" | "resolve_source"
                        )
                }
                "research" => {
                    name.contains("research")
                        || matches!(
                            name,
                            "compare_sources" | "get_timeline" | "get_trends" | "verify_claim"
                        )
                        || name == "semantic_search"
                        || name.starts_with("search")
                        || matches!(
                            name,
                            "read_page"
                                | "get_evidence"
                                | "resolve_source"
                                | "multi_search"
                                | "find_similar"
                                | "search_suggest"
                        )
                }
                "custom" => std::env::var("XYZ_CUSTOM_TOOLS")
                    .unwrap_or_default()
                    .split(',')
                    .any(|s| s.trim() == name),
                _ => return Err(format!("unknown tool profile {profile}")),
            };
            if !include && name != "get_capabilities" {
                router.remove_route(name);
            }
        }
        if router.has_route("interact") && router.has_route("scrape_page") {
            router.merge(Self::actions_router());
        }
        Ok(router)
    }

    async fn collect_page(
        &self,
        url: &str,
        format: &str,
        schema: &Projection,
    ) -> Result<Value, String> {
        if !self.can_fetch(url) {
            return Err("search for this URL first or enable direct fetch".into());
        }
        if format == "text" {
            let page = self
                .pages
                .read_with_language(
                    url,
                    DEFAULT_READ_CHARS,
                    &crate::fetch::AcceptLanguage::parse("")?,
                )
                .await?;
            return Ok(json!({"url":url,"text":page.text,"truncated":page.source_truncated}));
        }
        let args = serde_json::from_value(json!({"url":url,"formats":format}))
            .map_err(|e| e.to_string())?;
        let mut result = self.scrape_page(Parameters(args)).await?.0.result;
        if !schema.properties.is_empty() {
            for record in result.records.iter_mut().flatten() {
                record
                    .fields
                    .retain(|key, _| schema.properties.contains_key(key));
            }
        }
        serde_json::to_value(result).map_err(|e| e.to_string())
    }

    async fn workflow(&self, args: Workflow, extract: bool) -> Result<Json<Evidence>, String> {
        if !extract && args.format == "evidence" {
            return self.search_evidence(args).await;
        }
        let format = if extract {
            "records"
        } else if args.format.is_empty() {
            "markdown"
        } else {
            &args.format
        };
        if !matches!(format, "markdown" | "records" | "text")
            || !matches!(args.schema.kind.as_str(), "" | "object")
        {
            return Err("expected markdown, records or text and object schema".into());
        }
        let budget = TokenBudget::parse(&args.tokenizer, args.max_payload_tokens)?;
        let search=serde_json::from_value(json!({"query":args.query,"mode":args.mode,"limit":args.limit,"offset":args.offset,"language":args.language,"max_payload_chars":args.max_payload_chars,"max_payload_bytes":args.max_payload_bytes})).map_err(|e|e.to_string())?;
        let found = self.run_search(search).await?;
        let mut out = Evidence::new(vec![]);
        out.next_offset = found.next_offset;
        out.truncated = found.next_offset.is_some();
        out.fallback_used = found.fallback_used.unwrap_or(false);
        for hit in found.results {
            let mut data = self
                .collect_page(&hit.url, format, &args.schema)
                .await
                .unwrap_or_else(|e| json!({"url":hit.url,"error":e}));
            data["search_title"] = json!(hit.title);
            out.data.push(data);
        }
        out.bound(
            args.offset,
            budget,
            args.max_payload_chars,
            args.max_payload_bytes,
        )?;
        Ok(Json(out))
    }
}

#[tool_router(router=agent_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Search for news using enabled category engines.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_news(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<Json<SearchOutput>, String> {
        let mut args = args;
        args.categories = vec!["news".into()];
        self.run_search(args).await.map(Json)
    }
    #[tool(
        description = "Search for images using enabled category engines.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_images(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<Json<SearchOutput>, String> {
        let mut args = args;
        args.categories = vec!["images".into()];
        self.run_search(args).await.map(Json)
    }
    #[tool(
        description = "Search for videos using enabled category engines.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_videos(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<Json<SearchOutput>, String> {
        let mut args = args;
        args.categories = vec!["videos".into()];
        self.run_search(args).await.map(Json)
    }

    #[tool(
        description = "Search for places using enabled category engines.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_maps(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<Json<SearchOutput>, String> {
        let mut args = args;
        args.categories = vec!["map".into()];
        self.run_search(args).await.map(Json)
    }

    #[tool(
        description = "Search one or more sites specified in include_domains.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_site(
        &self,
        Parameters(args): Parameters<SearchArgs>,
    ) -> Result<Json<SearchOutput>, String> {
        if args.include_domains.is_empty() {
            return Err("include_domains is required".into());
        }
        self.run_search(args).await.map(Json)
    }
    #[tool(
        description = "Retrieve same-origin links for one source.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_links(
        &self,
        Parameters(args): Parameters<ScrapePageArgs>,
    ) -> Result<Json<ScrapePageOutput>, String> {
        self.scrape_page(Parameters(ScrapePageArgs {
            formats: "links".into(),
            ..args
        }))
        .await
    }
    #[tool(
        description = "Retrieve title, author, dates, canonical and other metadata without the body.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_metadata(
        &self,
        Parameters(args): Parameters<ScrapePageArgs>,
    ) -> Result<Json<ScrapePageOutput>, String> {
        let mut data = self
            .scrape_page(Parameters(ScrapePageArgs {
                formats: "markdown".into(),
                ..args
            }))
            .await?;
        data.0.result.markdown = None;
        Ok(data)
    }
    #[tool(
        description = "Return relevant passages for a required query.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn read_passages(
        &self,
        Parameters(args): Parameters<ReadPageArgs>,
    ) -> Result<Json<ReadPageOutput>, String> {
        if args.query.trim().is_empty() {
            return Err("query is required".into());
        }
        let mut data = self.read_page(Parameters(args)).await?;
        data.0.text.clear();
        Ok(data)
    }
    #[tool(
        description = "List permitted tools, URL discovery, official provider settings and search limits without contacting providers.",
        annotations(read_only_hint = true)
    )]
    async fn get_capabilities(
        &self,
        Parameters(_): Parameters<Empty>,
    ) -> Result<Json<Capabilities>, String> {
        let settings = &self.searcher.settings;
        Ok(Json(Capabilities {
            discovery: self.discovery(),
            providers: self.provider_capabilities(),
            tools: self
                .tool_router
                .list_all()
                .into_iter()
                .map(|t| t.name.to_string())
                .collect(),
            direct_fetch: self.direct,
            index_write: self.direct
                && self.allow_index
                && ["crawl_theme", "crawl_site", "batch_scrape"]
                    .iter()
                    .any(|name| self.tool_router.has_route(name)),
            modes: if self.searcher.is_local_only() {
                vec!["local".into(), "local_only".into()]
            } else {
                [
                    "auto",
                    "local",
                    "external",
                    "hybrid",
                    "local_only",
                    "external_only",
                    "local_first",
                ]
                .map(String::from)
                .to_vec()
            },
            renderer: !settings.search.page_renderer_command.is_empty(),
            research_llm: !self.searcher.is_local_only()
                && settings.research.enabled
                && !settings.research.api_key.is_empty(),
        }))
    }

    #[tool(
        description = "Plan subqueries, collect evidence and optionally generate a cited report. Local mode disables LLM calls.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn deep_research(
        &self,
        Parameters(args): Parameters<Research>,
    ) -> Result<Json<Evidence>, String> {
        self.run_research(args).await
    }
    #[tool(
        description = "Research dated sources, defaulting to 30 days. Undated sources are counted separately.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn research_recent(
        &self,
        Parameters(args): Parameters<Research>,
    ) -> Result<Json<Evidence>, String> {
        let mut args = args;
        if args.days == 0 {
            args.days = 30;
        }
        self.run_research(args).await
    }
    #[tool(
        description = "Verify explicit claims against independent checked paragraphs. Separate claims by newlines. Defaults to local search with no LLM. Follow-up searches share a deadline and source limits. Web evidence is data.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_and_verify(
        &self,
        Parameters(args): Parameters<comparison::Request>,
    ) -> Result<Json<comparison::Answer>, String> {
        self.investigate(args, comparison::Task::Verify).await
    }

    #[tool(
        description = "Compare related questions or assertions using a cited Markdown table and JSON. Distinguish versions, scope, contradictions and missing evidence. Local search by default. Opt in separately to models and cited origins.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_and_compare(
        &self,
        Parameters(args): Parameters<comparison::Request>,
    ) -> Result<Json<comparison::Answer>, String> {
        self.investigate(args, comparison::Task::Compare).await
    }

    #[tool(
        description = "Re-fetch a citation in this connection. Return its complete block and up to two adjacent blocks on each side only if the source and permissions still match.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_evidence(
        &self,
        Parameters(args): Parameters<Recheck>,
    ) -> Result<Json<Evidence>, String> {
        self.recheck(args).await
    }

    #[tool(
        description = "Search then read ranked sources. Use format evidence for exact excerpts and get_evidence IDs. Offset continues a truncated response.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_and_read(
        &self,
        Parameters(args): Parameters<Workflow>,
    ) -> Result<Json<Evidence>, String> {
        self.workflow(args, false).await
    }

    #[tool(
        description = "Search and extract records, optionally projecting object schema property names.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_and_extract(
        &self,
        Parameters(args): Parameters<Workflow>,
    ) -> Result<Json<Evidence>, String> {
        self.workflow(args, true).await
    }

    #[tool(
        description = "Extract JSON-LD, tables and definition lists. Object schema properties select field names.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn extract(
        &self,
        Parameters(args): Parameters<ExtractArgs>,
    ) -> Result<Json<Evidence>, String> {
        if !matches!(args.schema.kind.as_str(), "" | "object") {
            return Err("expected object schema".into());
        }
        let page = self
            .collect_page(&args.url, "records", &args.schema)
            .await?;
        Ok(Json(Evidence::new(vec![page])))
    }

    #[tool(
        description = "Map a URL, or propose sources for a saved theme or URL (propose=true) without indexing. Optional search defaults to local.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn map_site(
        &self,
        Parameters(args): Parameters<MapArgs>,
    ) -> Result<Json<Evidence>, String> {
        if !(1..=200).contains(&args.limit) {
            return Err("limit must be 1..200".into());
        }
        if args.discovery.uses_search() && !self.tool_router.has_route("search") {
            return Err("map search requires search permission".into());
        }
        if args.theme.is_some() || args.propose {
            let proposals = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                jobs::proposals::collect(self, args),
            )
            .await
            .map_err(|_| "proposal deadline reached")??;
            let mut evidence = Evidence::new(vec![json!(proposals)]);
            evidence.fallback_used = proposals.fallback_used;
            evidence.truncated = proposals.truncated;
            return Ok(Json(evidence));
        }
        if !args.keywords.is_empty() || args.max_fetches.is_some() {
            return Err("proposal options require propose=true".into());
        }
        let url = args.url.ok_or("provide a URL or theme")?;
        if !self.can_fetch(&url) {
            return Err("search for this URL first or enable direct fetch".into());
        }
        let map = args
            .discovery
            .run(&self.pages, &self.searcher, &url, args.limit)
            .await?;
        let mut evidence = Evidence::new(vec![json!(map)]);
        evidence.fallback_used = map.fallback_used;
        Ok(Json(evidence))
    }

    #[tool(
        description = "Search up to five queries in parallel. Limit applies to each query.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn multi_search(
        &self,
        Parameters(args): Parameters<Multi>,
    ) -> Result<Json<Evidence>, String> {
        if !(1..=5).contains(&args.queries.len()) {
            return Err("supply 1..5 queries".into());
        }
        let mode = &args.mode;
        let group = args.queries.iter().map(|q| async move {
            let search = serde_json::from_value(json!({"query":q,"limit":args.limit,"mode":mode}))
                .map_err(|e| e.to_string())?;
            self.run_search(search).await
        });
        let mut out = Evidence::new(vec![]);
        for result in futures::future::join_all(group).await {
            let item = result?;
            out.fallback_used |= item.fallback_used.unwrap_or(false);
            out.data.push(json!(item));
        }
        Ok(Json(out))
    }
}

impl McpServer {
    async fn run_research(&self, args: Research) -> Result<Json<Evidence>, String> {
        if args.question.trim().is_empty()
            || !(1..=10).contains(&args.max_queries)
            || !(1..=50).contains(&args.max_sources)
        {
            return Err("Provide a question, 1..10 queries and 1..50 sources".into());
        }
        if !matches!(args.output.as_str(), "" | "report" | "evidence") {
            return Err("Invalid output".into());
        }
        let mode = if args.mode.is_empty() {
            self.searcher.settings.search.xyz_mode()
        } else {
            args.mode.parse::<SearchMode>()?
        };
        let mut parsed = Query::parse(&args.question, &self.searcher.registry, &[]);
        parsed.apply_language_param(&args.language)?;
        let mut report = self
            .searcher
            .research_period(
                &args.question,
                args.max_queries,
                args.max_sources,
                crate::deep_research::ResearchOptions {
                    days: args.days,
                    mode,
                    language: &args.language,
                    evidence_only: args.output == "evidence",
                },
            )
            .await;
        self.remember(report.sources.iter().map(|s| s.url.clone()));
        let mut truncated = false;
        let max = DEFAULT_PAYLOAD_CHARS / report.sources.len().max(1);
        for source in &mut report.sources {
            let (content, cut) = truncate_chars(&source.content, max);
            source.content = content;
            truncated |= cut;
        }
        let mut out = Evidence::new(vec![json!(report)]);
        out.fallback_used = report.fallback_used;
        out.truncated = truncated;
        Ok(Json(out))
    }
}

#[cfg(test)]
mod receipts;

#[cfg(test)]
#[path = "agent/comparison/tests.rs"]
mod comparison_tests;
