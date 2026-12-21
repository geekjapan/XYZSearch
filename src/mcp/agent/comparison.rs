// SPDX-License-Identifier: AGPL-3.0-or-later
//! One acquisition per candidate, even when a page answers several questions.
use super::*;
use crate::evidence::SourceDocument;
use crate::results::dedup_key;
use std::collections::BTreeSet;
use tokio::time::{Duration, Instant};

mod findings;
mod metadata;
mod report;
mod select;
use findings::Finding;
pub(super) use metadata::Facts;

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Task {
    Verify,
    Compare,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    /// Up to five questions or statements. Put each on its own line.
    question: String,
    /// local by default. Choosing auto, hybrid or external permits external search.
    #[serde(default = "local")]
    mode: SearchMode,
    #[serde(default)]
    language: String,
    /// 1..10 search attempts including follow-ups.
    #[serde(default = "default_queries")]
    max_queries: usize,
    /// 1..12 page reads including failures, across all questions and references.
    #[serde(default = "default_sources")]
    max_sources: usize,
    /// 1..120000 ms, also capped by the configured research deadline.
    #[serde(default = "timeout_ms")]
    timeout_ms: u64,
    /// 512..128000 bytes of structured JSON. No partial quotations.
    #[serde(default = "default_payload_bytes")]
    max_payload_bytes: usize,
    /// Exact publisher hostnames, as hints only. They never grant access.
    #[serde(default)]
    primary_domains: Vec<String>,
    /// Try a cited primary domain once, only within existing URL permissions.
    #[serde(default)]
    follow_references: bool,
    /// Request a cited report from the configured model. Disabled in local mode.
    #[serde(default)]
    report: bool,
}

fn timeout_ms() -> u64 {
    30_000
}
fn local() -> SearchMode {
    SearchMode::LocalOnly
}

/// Keep publication dates distinct from revisions and our own retrieval times.
#[derive(Default, Serialize, JsonSchema)]
struct Coverage {
    published: Option<recent::Window>,
    modified: Option<recent::Window>,
    undated: usize,
}

impl Coverage {
    fn from_sources(sources: &[Value]) -> Self {
        let mut coverage = Self::default();
        for source in sources.iter().filter(|s| s["status"] == "verified") {
            let date = |key: &str| {
                chrono::DateTime::parse_from_rfc3339(source[key].as_str()?)
                    .ok()
                    .map(|d| d.to_utc().date_naive())
            };
            let published = date("published_at");
            let modified = date("modified_at");
            if let Some(day) = published {
                recent::Window::observe(&mut coverage.published, day);
            }
            if let Some(day) = modified {
                recent::Window::observe(&mut coverage.modified, day);
            }
            if published.is_none() && modified.is_none() {
                coverage.undated += 1;
            }
        }
        coverage
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Answer {
    task: Task,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<Coverage>,
    items: Vec<Finding>,
    sources: Vec<Value>,
    queries: Vec<Value>,
    unresolved: Vec<usize>,
    search_network: Option<bool>,
    source_attempts: usize,
    query_attempts: usize,
    elapsed_ms: u64,
    stop: &'static str,
    markdown: String,
    model_status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<String>,
    note: &'static str,
}

impl Answer {
    fn fits(&self, limit: usize) -> bool {
        serde_json::to_string(self)
            .is_ok_and(|v| v.len() <= limit && v.chars().count() <= MAX_PAYLOAD_CHARS)
    }

    fn refresh(&mut self) {
        self.coverage = (!self.sources.is_empty()).then(|| Coverage::from_sources(&self.sources));
        self.unresolved = self
            .items
            .iter()
            .filter(|i| i.open())
            .map(|i| i.item)
            .collect();
        self.markdown = findings::markdown(&self.items, &self.sources);
    }
}

struct Run<'a> {
    server: &'a McpServer,
    request: Request,
    questions: Vec<String>,
    documents: Vec<SourceDocument>,
    seen: BTreeSet<String>,
    answer: Answer,
}

impl McpServer {
    pub(super) async fn investigate(
        &self,
        request: Request,
        task: Task,
    ) -> Result<Json<Answer>, String> {
        let now = Instant::now();
        let _slot = self
            .searcher
            .research_slots
            .try_acquire()
            .map_err(|_| "too many concurrent research requests; retry later")?;
        let questions = select::questions(&request.question)?;
        if !(1..=10).contains(&request.max_queries)
            || !(1..=12).contains(&request.max_sources)
            || !(1..=120_000).contains(&request.timeout_ms)
            || !(512..=MAX_PAYLOAD_BYTES).contains(&request.max_payload_bytes)
        {
            return Err(
                "expected 1..10 queries, 1..12 sources, 1..120000 ms and 512..128000 bytes".into(),
            );
        }
        if request.primary_domains.len() > 8
            || request.primary_domains.iter().any(|d| {
                d.len() > 253
                    || !d.contains('.')
                    || d.split('.').any(|part| {
                        part.is_empty()
                            || part.len() > 63
                            || part.starts_with('-')
                            || part.ends_with('-')
                            || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                    })
            })
        {
            return Err("provide up to eight exact primary domain names".into());
        }
        if request.follow_references && request.primary_domains.is_empty() {
            return Err("following citations requires explicit primary_domains".into());
        }
        let mut parsed = Query::parse(&questions[0], &self.searcher.registry, &[]);
        parsed.apply_language_param(&request.language)?;
        let deadline = now
            + Duration::from_millis(request.timeout_ms).min(Duration::from_secs(
                self.searcher.settings.research.deadline.max(1),
            ));
        let mut answer = Answer {
            task,
            coverage: None,
            items: findings::analyze(&questions, &[], &mut []),
            sources: Vec::new(),
            queries: Vec::new(),
            unresolved: Vec::new(),
            search_network: Some(false),
            source_attempts: 0,
            query_attempts: 0,
            elapsed_ms: 0,
            stop: "complete",
            markdown: String::new(),
            model_status: if request.report {
                "unavailable"
            } else {
                "not_requested"
            },
            report: None,
            note: UNTRUSTED,
        };
        answer.refresh();
        // Search can return more candidates than the read or response budget.
        // Never grant the session access to candidates the user did not see.
        let mut scoped = self.clone();
        let permissions = self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        scoped.seen = Arc::new(std::sync::Mutex::new(permissions));
        scoped.evidence = Default::default();
        let mut run = Run {
            server: &scoped,
            request,
            questions,
            documents: Vec::new(),
            seen: BTreeSet::new(),
            answer,
        };
        let stop = tokio::time::timeout_at(deadline, run.execute())
            .await
            .unwrap_or(Ok("timeout"))?;
        let mut out = run.answer;
        // If a read was interrupted or a passage was too large to return, it
        // could have changed the result. Preserve earlier evidence for review.
        if out.source_attempts > out.sources.len() {
            for item in &mut out.items {
                item.assessment = crate::evidence::assessment::Assessment::Undetermined;
            }
            out.refresh();
        }
        out.elapsed_ms = now.elapsed().as_millis() as u64;
        out.stop = stop;
        let limit = run.request.max_payload_bytes;
        if !out.fits(limit) {
            out.stop = "response_limit";
            if out.report.take().is_some() {
                out.model_status = "omitted";
            }
            if !out.fits(limit) {
                out.items.clear();
                out.coverage = None;
                out.unresolved = (1..=run.questions.len()).collect();
                out.sources.clear();
                out.queries.clear();
                out.markdown.clear();
            }
        }
        self.publish_sources(&scoped, &out.sources);
        Ok(Json(out))
    }
}

impl Run<'_> {
    async fn execute(&mut self) -> Result<&'static str, String> {
        let plans = self
            .questions
            .iter()
            .map(|q| select::queries(q, self.answer.task))
            .collect::<Vec<_>>();
        let mut attempted = BTreeSet::new();
        for round in 0..plans.iter().map(Vec::len).max().unwrap_or_default() {
            for (i, plan) in plans.iter().enumerate() {
                let Some(query) = plan.get(round) else {
                    continue;
                };
                if round > 0 && !self.answer.items[i].open() {
                    continue;
                }
                if !attempted.insert(query.to_lowercase()) {
                    continue;
                }
                if !self.room() {
                    return Ok("response_limit");
                }
                if self.answer.query_attempts >= self.request.max_queries {
                    return Ok("query_limit");
                }
                if self.answer.source_attempts >= self.request.max_sources {
                    return Ok("source_limit");
                }
                // Two opposite claims can have the same neutral lookup. Reserve
                // one read per distinct remaining first-round search, bounded
                // by the actual budget left after this query.
                let later = if round == 0 {
                    plans[i + 1..]
                        .iter()
                        .filter_map(|p| p.first())
                        .map(|q| q.to_lowercase())
                        .filter(|q| !attempted.contains(q))
                        .collect::<BTreeSet<_>>()
                        .len()
                        .min(self.request.max_queries - self.answer.query_attempts - 1)
                } else {
                    0
                };
                if let Some(stop) = self.search(i, query, round, later).await? {
                    return Ok(stop);
                }
            }
            if self.answer.unresolved.is_empty() {
                break;
            }
        }
        if self.request.report
            && self.server.tool_router.has_route("deep_research")
            && let Some(model) = self.server.searcher.research_model(self.request.mode)
            && self
                .answer
                .items
                .iter()
                .any(|item| !item.evidence.is_empty())
        {
            self.answer.model_status = "attempted";
            self.answer.report = report::generate(&model, &self.answer).await;
            self.answer.model_status = if self.answer.report.is_some() {
                "generated"
            } else {
                "rejected"
            };
        }
        Ok(if self.answer.unresolved.is_empty() {
            "complete"
        } else {
            "insufficient_evidence"
        })
    }

    fn room(&self) -> bool {
        self.answer
            .fits(self.request.max_payload_bytes.saturating_sub(32))
    }

    async fn search(
        &mut self,
        index: usize,
        query: &str,
        round: usize,
        later: usize,
    ) -> Result<Option<&'static str>, String> {
        let request =
            serde_json::from_value(json!({"query":query,"mode":self.request.mode.as_str(),
            "language":self.request.language,"limit":MAX_LIMIT}))
            .map_err(|e| e.to_string())?;
        self.answer.query_attempts += 1;
        let sent = self.answer.search_network == Some(true);
        if !sent && self.request.mode != SearchMode::LocalOnly {
            self.answer.search_network = None;
        }
        let (search, network) = crate::network::observe(self.server.run_search(request)).await;
        self.answer.search_network = Some(sent || network);
        let mut trace =
            json!({"item":index+1, "query":query,"follow_up":round>0,"network":network});
        let search = match search {
            Ok(s) => s,
            Err(_) => {
                trace["status"] = json!("failed");
                self.answer.queries.push(trace);
                return Ok(None);
            }
        };
        trace["hits"] = json!(search.results.len());
        trace["failed_engines"] = json!(search.unresponsive_engines.len());
        trace["fallback_reason"] = json!(search.fallback_reason);
        self.answer.queries.push(trace);
        if !self.room() {
            return Ok(Some("response_limit"));
        }
        let hits = select::select(
            query,
            search.results,
            &self.request.primary_domains,
            &self.seen,
        );
        let remaining = self.request.max_sources - self.answer.source_attempts;
        let reserved = later.min(remaining.saturating_sub(1));
        for hit in hits {
            if reserved > 0 && self.answer.source_attempts >= self.request.max_sources - reserved {
                break;
            }
            if self.answer.source_attempts >= self.request.max_sources {
                return Ok(Some("source_limit"));
            }
            let indexed = self.server.index_time(&hit).await;
            let id = self.answer.sources.len() + 1;
            let Some(references) = self.read(&hit.url, indexed, None, &hit.engines).await? else {
                return Ok(Some("response_limit"));
            };
            if self.request.follow_references
                && self.answer.source_attempts < self.request.max_sources - reserved
            {
                for url in references {
                    if !select::primary(&url, &self.request.primary_domains)
                        || !self.server.can_fetch(&url)
                        || self.seen.contains(&dedup_key(&url))
                    {
                        continue;
                    }
                    if self.answer.source_attempts >= self.request.max_sources {
                        return Ok(Some("source_limit"));
                    }
                    if self.read(&url, None, Some(id), &[]).await?.is_none() {
                        return Ok(Some("response_limit"));
                    }
                    break;
                }
            }
        }
        Ok(None)
    }

    async fn read(
        &mut self,
        url: &str,
        indexed_at: Option<String>,
        cited_by: Option<usize>,
        engines: &[String],
    ) -> Result<Option<Vec<String>>, String> {
        if !self.server.can_fetch(url) || !self.seen.insert(dedup_key(url)) {
            return Ok(Some(Vec::new()));
        }
        self.answer.source_attempts += 1;
        let (mut source, facts) = self
            .server
            .comparison_source(url, &self.questions, indexed_at)
            .await
            .unwrap_or_else(|_| (json!({"url":url,"status":"unavailable"}), None));
        if source["status"] == "block_too_large" {
            return Ok(None);
        }
        let number = self.answer.sources.len() + 1;
        source["id"] = json!(number);
        source["query_id"] = json!(self.answer.query_attempts);
        source["engines"] = json!(engines);
        source["cited_by"] = json!(cited_by);
        let mut links = Vec::new();
        if let Some(facts) = facts
            && source["status"] == "verified"
        {
            let target = source["source_url"].as_str().unwrap_or(url).to_owned();
            self.seen.insert(dedup_key(&target));
            source["primary_candidate"] =
                json!(select::primary(&target, &self.request.primary_domains));
            source["doi"] = json!(facts.doi);
            source["arxiv"] = json!(facts.arxiv);
            source["published_at"] = json!(facts.published_at);
            source["modified_at"] = json!(facts.modified_at);
            source["references"] = json!(facts.references);
            links = facts.references.into_iter().map(|r| r.url).collect();
            self.documents.push(SourceDocument {
                id: number.to_string(),
                url: target,
                canonical_url: facts.canonical,
                title: String::new(),
                text: facts.text,
                timestamps: SourceTimestamps::new(
                    facts.published_at,
                    facts.modified_at,
                    source["retrieved_at"].as_str().unwrap_or("").into(),
                ),
                merged_sources: self
                    .answer
                    .sources
                    .iter()
                    .filter(|prior| {
                        (source["doi"].is_string() && prior["doi"] == source["doi"])
                            || source["arxiv"]
                                .as_str()
                                .zip(prior["arxiv"].as_str())
                                .is_some_and(|(a, b)| {
                                    metadata::paper_id(a) == metadata::paper_id(b)
                                })
                    })
                    .filter_map(|prior| prior["source_url"].as_str().map(str::to_owned))
                    .collect(),
            });
        }
        let mut sources = self.answer.sources.clone();
        sources.push(source);
        let questions = self.questions.clone();
        let docs = self.documents.clone();
        let (items, sources) = off_thread(move || {
            let items = findings::analyze(&questions, &docs, &mut sources);
            Ok((items, sources))
        })
        .await?;
        let older = std::mem::replace(&mut self.answer.items, items);
        let previous = std::mem::replace(&mut self.answer.sources, sources);
        self.answer.refresh();
        if !self.room() {
            self.answer.items = older;
            self.answer.sources = previous;
            self.answer.refresh();
            return Ok(None);
        }
        Ok(Some(links))
    }
}
