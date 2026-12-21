// SPDX-License-Identifier: AGPL-3.0-or-later
//! Recheckable citations associated with a single MCP connection.
//! Keep only a locator and the digests of the checked version, never the
//! response body, the query, credentials, or a copy of the excerpt.

use super::*;
use crate::{
    content::{BodySource, ContentChunk, Selection},
    evidence::{self, VerificationStatus, content_terms},
    fetch::{AcceptLanguage, ConditionalHeaders, FetchError, ServedBody},
};
use scraper::{ElementRef, Html, Selector};
use std::time::{Duration, Instant};

const RETAIN: usize = 128;
const TTL: Duration = Duration::from_secs(900);
const UNAVAILABLE: &str = "unknown, expired or unauthorized evidence ID";

#[derive(Clone, PartialEq)]
struct Version {
    resolved: String,
    source: Option<BodySource>,
    document: String,
    markdown: String,
    position: usize,
    excerpt: String,
}

#[derive(Clone)]
struct Receipt {
    id: String,
    owner: String,
    issued: Instant,
    url: String,
    version: Version,
    retrieved_at: String,
    indexed_at: Option<String>,
}

#[derive(Default)]
pub(in crate::mcp) struct Ledger(VecDeque<Receipt>);
impl Ledger {
    fn insert(&mut self, receipt: Receipt) {
        if self.0.len() >= RETAIN {
            self.0.pop_front();
        }
        self.0.push_back(receipt);
    }

    fn find(&mut self, owner: &str, id: &str) -> Result<Receipt, String> {
        self.0.retain(|r| r.issued.elapsed() < TTL);
        self.0
            .iter()
            .find(|r| r.id == id && r.owner == owner)
            .cloned()
            .ok_or_else(|| UNAVAILABLE.into())
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Recheck {
    evidence_id: String,
    /// Adjacent complete blocks on each side, 0–2 (default 1).
    #[serde(default = "one")]
    context: usize,
    #[serde(default)]
    tokenizer: String,
    #[serde(default)]
    max_payload_tokens: usize,
    #[serde(default = "default_payload_chars")]
    max_payload_chars: usize,
    #[serde(default = "default_payload_bytes")]
    max_payload_bytes: usize,
}
fn one() -> usize {
    1
}

struct Citation {
    version: Version,
    language: Option<String>,
    excerpt: Value,
    context: Vec<Value>,
    context_only: bool,
}

fn digest(s: &str) -> String {
    crate::crawl::body_digest(s.as_bytes())
        .trim_start_matches("sha256:")
        .into()
}

/// Only claim a DOM location for one unambiguous literal, visible paragraph.
/// Markup insertion, repetitions and generated text do not justify a guess.
fn dom_path(html: &Html, markdown: &str, quote: &str) -> Option<String> {
    if markdown.match_indices(quote).take(2).count() != 1 {
        return None;
    }
    let selector = Selector::parse("p").ok()?;
    let mut matches = html.select(&selector).filter(|element| {
        let mut children = element.children();
        let Some(node) = children.next() else {
            return false;
        };
        children.next().is_none()
            && node.value().as_text().is_some_and(|t| t.trim() == quote)
            && crate::content::field_nodes(*element).any(|n| n.id() == node.id())
    });
    let matched = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let mut parts = Vec::new();
    for el in std::iter::once(matched).chain(matched.ancestors().filter_map(ElementRef::wrap)) {
        let name = el.value().name();
        if parts.len() >= 32
            || name.len() > 48
            || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return None;
        }
        let n = 1 + el
            .prev_siblings()
            .filter_map(ElementRef::wrap)
            .filter(|n| n.value().name() == name)
            .count();
        parts.push(format!("{name}:nth-of-type({n})"));
    }
    parts.reverse();
    let path = parts.join(" > ");
    let css = Selector::parse(&path).ok()?;
    let mut found = html.select(&css);
    (found.next()?.id() == matched.id() && found.next().is_none()).then_some(path)
}

fn best_block(blocks: &[ContentChunk], query: &str) -> Option<usize> {
    let terms = content_terms(query);
    let target = query.trim().to_lowercase();
    blocks
        .iter()
        .filter_map(|block| {
            let text = content_terms(&block.text);
            let heading = content_terms(&block.heading_path.join(" "));
            let literal = block.text.to_lowercase().contains(&target);
            let score = usize::from(literal) * (terms.len() + 1) * 3
                + terms.intersection(&text).count() * 2
                + terms.intersection(&heading).count();
            if score == 0 {
                return None;
            }
            // Reserve room for the provenance envelope when ranking complete
            // candidates. The definitive check uses the serialized row below.
            let compact = block.text.len() <= MAX_PAYLOAD_CHARS / 6
                || TokenBudget::default()
                    .fits(
                        &span(block),
                        MAX_PAYLOAD_CHARS - 2048,
                        MAX_PAYLOAD_BYTES - 4096,
                    )
                    .unwrap_or(false);
            Some((compact, score, std::cmp::Reverse(block.index)))
        })
        .max()
        .map(|(_, _, i)| i.0)
}

fn span(block: &ContentChunk) -> Value {
    json!({"text":block.text, "headings":block.heading_path, "kind":block.kind,
        "start_char":block.char_start, "end_char":block.char_end,
        "coordinate_space":"markdown_unicode_scalars", "raw_byte_start":null,"raw_byte_end":null,
        "sha256":digest(&block.text)})
}

enum SelectionGoal {
    Match(String),
    Recheck(Version, usize),
    Compare(Vec<String>),
}

struct Quoted {
    citations: Vec<Citation>,
    facts: Option<super::comparison::Facts>,
}

fn citation(
    selection: Selection,
    body: String,
    robots: Option<String>,
    resolved: String,
    goal: SelectionGoal,
) -> Result<Quoted, &'static str> {
    let page = selection.parse(&body).map_err(|_| "unreadable")?;
    let directives = crate::crawl::page_directives(&page.html, robots.as_deref());
    // Markdown rendering can merge text nodes. When a scoped opt-out is
    // present, even an adjacent block can contain withdrawn text.
    let scoped = Selector::parse("[data-nosnippet]").expect("static selector");
    if directives.noindex
        || directives.max_snippet.is_some()
        || page.html.select(&scoped).next().is_some()
    {
        return Err("restricted");
    }
    let base = reqwest::Url::parse(&resolved).map_err(|_| "unreadable")?;
    let (markdown, truncated) = page.markdown(Some(&base), evidence::MAX_DOCUMENT_CHARS);
    let raw_hash = digest(&body);
    let md_hash = digest(&markdown);
    let (prior, context) = match &goal {
        SelectionGoal::Recheck(version, context) => (Some(version), *context),
        _ => (None, 0),
    };
    if prior.is_some_and(|v| {
        v.resolved != resolved
            || v.source != selection.source
            || v.document != raw_hash
            || v.markdown != md_hash
    }) {
        return Err("changed");
    }
    let blocks = crate::content::evidence_chunks(&markdown, truncated);
    let mut positions: Vec<usize> = match &goal {
        SelectionGoal::Match(query) => best_block(&blocks, query).into_iter().collect(),
        SelectionGoal::Recheck(v, _) => vec![v.position],
        SelectionGoal::Compare(questions) => questions
            .iter()
            .flat_map(|q| {
                let positions =
                    evidence::assessment::statements(q, blocks.iter().map(|b| b.text.as_str()));
                if positions.is_empty() {
                    best_block(&blocks, q).into_iter().collect()
                } else {
                    positions
                }
            })
            .collect(),
    };
    positions.sort_unstable();
    positions.dedup();
    if positions.is_empty() {
        return Err("no_match");
    }
    // Bound both DOM work and ledger occupancy to ten handles per source.
    if positions.len() > 10 {
        return Err("block_too_large");
    }
    let mut citations = Vec::with_capacity(positions.len());
    for position in positions {
        let block = blocks.get(position).ok_or("changed")?;
        let original: String = markdown
            .chars()
            .skip(block.char_start)
            .take(block.char_end - block.char_start)
            .collect();
        if original != block.text
            || evidence::verify_quote(&block.text, &original).status
                != VerificationStatus::ExactMatch
        {
            return Err("unverified");
        }
        let mut excerpt = span(block);
        if page.text.is_none() {
            excerpt["dom_path"] = json!(dom_path(&page.html, &markdown, &block.text));
        } else {
            excerpt["dom_path"] = Value::Null;
        }
        let context_only = matches!(goal, SelectionGoal::Compare(_))
            && (block.kind != crate::content::ChunkKind::Prose
                || (page.text.is_none() && !excerpt["dom_path"].is_string())
                || block
                    .heading_path
                    .iter()
                    .any(|h| evidence::assessment::qualified(h))
                || blocks[position.saturating_sub(1)..(position + 2).min(blocks.len())]
                    .iter()
                    .any(|nearby| {
                        nearby.index != position
                            && nearby.heading_path == block.heading_path
                            && evidence::assessment::qualified(&nearby.text)
                    }));
        let version = Version {
            resolved: resolved.clone(),
            source: selection.source,
            document: raw_hash.clone(),
            markdown: md_hash.clone(),
            position,
            excerpt: digest(&block.text),
        };
        if prior.is_some_and(|v| *v != version) {
            return Err("changed");
        }
        let context = blocks
            [position.saturating_sub(context)..(position + context + 1).min(blocks.len())]
            .iter()
            .filter(|b| b.index != position)
            .map(span)
            .collect();
        citations.push(Citation {
            version,
            language: crate::content::page_language(&page.html),
            excerpt,
            context,
            context_only,
        });
    }
    let facts = matches!(goal, SelectionGoal::Compare(_))
        .then(|| super::comparison::Facts::read(&page.html, &base, &markdown, directives.nofollow));
    Ok(Quoted { citations, facts })
}

fn failure(error: FetchError) -> &'static str {
    match error {
        FetchError::Access(_) => "restricted",
        FetchError::Upstream { status, .. } => match status.as_u16() {
            404 | 410 => "deleted",
            401 | 403 | 451 => "restricted",
            _ => "unavailable",
        },
        FetchError::Other(e) if e.contains("robots.txt") => "restricted",
        FetchError::Other(_) => "unavailable",
    }
}

impl McpServer {
    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.evidence
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Commit only the results that survived response-size checks. Temporary
    /// lookups and discarded receipts should not expire a user's earlier work.
    pub(super) fn publish_sources(&self, scoped: &Self, sources: &[Value]) {
        self.remember(
            sources
                .iter()
                .filter_map(|s| s["url"].as_str().map(str::to_owned)),
        );
        let mut issued = scoped.ledger();
        let mut session = self.ledger();
        for source in sources {
            for block in source["blocks"].as_array().into_iter().flatten() {
                if let Some(id) = block["evidence_id"].as_str()
                    && let Ok(receipt) = issued.find(&self.owner, id)
                {
                    session.insert(receipt);
                }
            }
        }
    }

    async fn citation_row(
        &self,
        url: &str,
        query: &str,
        indexed_at: Option<String>,
        prior: Option<Receipt>,
        context: usize,
    ) -> Result<Value, String> {
        let goal = match &prior {
            Some(receipt) => SelectionGoal::Recheck(receipt.version.clone(), context),
            None => SelectionGoal::Match(query.to_owned()),
        };
        let (row, quoted) = self.fetch_quotes(url, indexed_at.clone(), goal).await?;
        let Some(quoted) = quoted else {
            return Ok(row);
        };
        let cite = quoted
            .citations
            .into_iter()
            .next()
            .expect("matched citation");
        self.issue_quote(row, cite, prior, indexed_at)
    }

    pub(super) async fn comparison_source(
        &self,
        url: &str,
        questions: &[String],
        indexed_at: Option<String>,
    ) -> Result<(Value, Option<super::comparison::Facts>), String> {
        let (mut row, quoted) = self
            .fetch_quotes(
                url,
                indexed_at.clone(),
                SelectionGoal::Compare(questions.to_vec()),
            )
            .await?;
        let Some(quoted) = quoted else {
            return Ok((row, None));
        };
        let mut blocks = Vec::new();
        for cite in quoted.citations {
            let context_only = cite.context_only;
            let mut checked = self.issue_quote(row.clone(), cite, None, indexed_at.clone())?;
            let object = checked.as_object_mut().expect("citation object");
            let excerpt = object.remove("excerpt");
            let evidence_id = object.remove("evidence_id");
            if checked["status"] != "verified" {
                return Ok((checked, None));
            }
            blocks.push(json!({"excerpt":excerpt, "evidence_id":evidence_id,
                               "context_only":context_only}));
            row = checked;
        }
        if !blocks.is_empty() {
            row["status"] = json!("verified");
            row["blocks"] = json!(blocks);
        }
        Ok((row, quoted.facts))
    }

    async fn fetch_quotes(
        &self,
        url: &str,
        indexed_at: Option<String>,
        goal: SelectionGoal,
    ) -> Result<(Value, Option<Quoted>), String> {
        if !self.can_fetch(url) {
            return Err(UNAVAILABLE.into());
        }
        let reader = self.pages.explicit_read(None);
        let (fetched, network) = crate::network::observe(reader.served_resolved_with_origin(
            url,
            None,
            &AcceptLanguage::default(),
            &ConditionalHeaders::NONE,
        ))
        .await;
        let mut row = json!({"url":url, "indexed_at":indexed_at, "retrieved_at":null, "fetch_network":network});
        let (served, resolved, _, time) = match fetched {
            Ok(fetched) => fetched,
            Err(err) => {
                row["status"] = json!(failure(err));
                return Ok((row, None));
            }
        };
        row["retrieved_at"] = json!(time);
        let ServedBody::Markup {
            body,
            selection,
            x_robots_tag,
            ..
        } = served
        else {
            row["status"] = json!("unsupported_format");
            return Ok((row, None));
        };
        let parsed = crate::content::run_parser(move || {
            citation(selection, body, x_robots_tag, resolved, goal)
        })
        .await?;
        if !self.can_fetch(url) {
            return Err(UNAVAILABLE.into());
        }
        match parsed {
            Ok(quoted) => Ok((row, Some(quoted))),
            Err(reason) => {
                row["status"] = json!(reason);
                Ok((row, None))
            }
        }
    }

    fn issue_quote(
        &self,
        mut row: Value,
        cite: Citation,
        prior: Option<Receipt>,
        indexed_at: Option<String>,
    ) -> Result<Value, String> {
        let time = row["retrieved_at"]
            .as_str()
            .expect("successful read")
            .to_string();
        row["status"] = json!("verified");
        row["source_url"] = json!(cite.version.resolved);
        row["source"] = json!(cite.version.source);
        row["language"] = json!(cite.language);
        row["document_sha256"] = json!(cite.version.document);
        row["markdown_sha256"] = json!(cite.version.markdown);
        row["excerpt"] = cite.excerpt;
        // A handle must be usable with context=0 at the protocol maximum.
        // Check the actual maximum serialized response before allocating it.
        if prior.is_none() {
            let mut probe = row.clone();
            probe["originally_retrieved_at"] = json!(time);
            probe["evidence_id"] = json!("0".repeat(32));
            probe["context"] = json!([]);
            if !TokenBudget::default().fits(
                &Evidence::new(vec![probe]),
                MAX_PAYLOAD_CHARS,
                MAX_PAYLOAD_BYTES,
            )? {
                row["status"] = json!("block_too_large");
                row["excerpt"].as_object_mut().unwrap().remove("text");
                return Ok(row);
            }
        }
        if let Some(receipt) = prior {
            self.ledger().find(&self.owner, &receipt.id)?;
            row["evidence_id"] = json!(receipt.id);
            row["originally_retrieved_at"] = json!(receipt.retrieved_at);
            row["context"] = json!(cite.context);
        } else if self.tool_router.has_route("get_evidence") {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).map_err(|_| "cannot allocate evidence ID")?;
            let id = crate::engine::util::hex_encode(&bytes);
            row["evidence_id"] = json!(id);
            self.ledger().insert(Receipt {
                id,
                owner: self.owner.clone(),
                issued: Instant::now(),
                url: row["url"].as_str().expect("checked URL").to_owned(),
                version: cite.version,
                retrieved_at: time,
                indexed_at,
            });
        }
        Ok(row)
    }

    pub(super) async fn index_time(&self, hit: &SearchItem) -> Option<String> {
        if !matches!(hit.source_family.as_deref(), Some("local" | "hybrid")) {
            return None;
        }
        let index = self.searcher.local_index.get()?;
        let url = hit.url.clone();
        let unix = off_thread(move || index.indexed_at(&url)).await.ok()??;
        (unix != 0).then_some(())?;
        chrono::DateTime::from_timestamp(unix.try_into().ok()?, 0).map(|v| v.to_rfc3339())
    }

    pub(super) async fn search_evidence(&self, args: Workflow) -> Result<Json<Evidence>, String> {
        let budget = checked_budget(
            &args.tokenizer,
            args.max_payload_tokens,
            args.max_payload_chars,
            args.max_payload_bytes,
        )?;
        let request = serde_json::from_value(json!({"query":args.query,"mode":args.mode,
            "limit":args.limit,"offset":args.offset,"language":args.language}))
        .map_err(|e| e.to_string())?;
        let (search, network) = crate::network::observe(self.run_search(request)).await;
        let search = search?;
        let mut out = Evidence::new(Vec::new());
        out.search_network = Some(network);
        out.fallback_used = search.fallback_used.unwrap_or(false);
        out.fallback_reason = search.fallback_reason;
        out.next_offset = search.next_offset;
        out.truncated = out.next_offset.is_some();
        for (i, hit) in search.results.iter().enumerate() {
            let indexed_at = self.index_time(hit).await;
            let mut row = self
                .citation_row(&hit.url, &args.query, indexed_at, None, 0)
                .await?;
            row["search_network"] = json!(network);
            if row["status"] == "verified" {
                row["search_title"] = json!(hit.title);
            }
            row["engines"] = json!(hit.engines);
            row["published_at"] = json!(hit.published_date);
            out.data.push(row);
            if !budget.fits(&out, args.max_payload_chars, args.max_payload_bytes)? {
                if i > 0 {
                    out.data.pop();
                    out.next_offset = Some(args.offset + i);
                } else {
                    if i + 1 < search.results.len() {
                        out.next_offset = Some(args.offset + 1);
                    }
                    reduce_to_reference(&mut out);
                }
                out.truncated = true;
                break;
            }
        }
        fit_response(out, budget, args.max_payload_chars, args.max_payload_bytes)
    }

    pub(super) async fn recheck(&self, args: Recheck) -> Result<Json<Evidence>, String> {
        if args.context > 2 {
            return Err("context must be 0, 1 or 2".into());
        }
        let budget = checked_budget(
            &args.tokenizer,
            args.max_payload_tokens,
            args.max_payload_chars,
            args.max_payload_bytes,
        )?;
        let prior = self.ledger().find(&self.owner, &args.evidence_id)?;
        let row = self
            .citation_row(
                &prior.url.clone(),
                "",
                prior.indexed_at.clone(),
                Some(prior),
                args.context,
            )
            .await?;
        let mut out = Evidence::new(vec![row]);
        if !budget.fits(&out, args.max_payload_chars, args.max_payload_bytes)? {
            out.truncated = true;
            out.data[0].as_object_mut().unwrap().remove("context");
            out.note = if args.max_payload_chars == MAX_PAYLOAD_CHARS
                && args.max_payload_bytes == MAX_PAYLOAD_BYTES
                && args.max_payload_tokens == 0
            {
                format!("{UNTRUSTED} Adjacent blocks exceed the maximum. Request context=0.")
            } else {
                format!("{UNTRUSTED} Retry get_evidence with a larger budget for context.")
            };
            if !budget.fits(&out, args.max_payload_chars, args.max_payload_bytes)? {
                reduce_to_reference(&mut out);
            }
        }
        fit_response(out, budget, args.max_payload_chars, args.max_payload_bytes)
    }
}

fn reduce_to_reference(out: &mut Evidence) {
    out.truncated = true;
    let row = &mut out.data[0];
    if row["evidence_id"].is_string() {
        *row = json!({"evidence_id":row["evidence_id"]});
        out.note = "Retry get_evidence with a larger budget and context=0.".into();
    } else {
        if row["status"] == "verified" {
            *row = json!({"status":"budget_exceeded"});
        } else {
            *row = json!({"status":row["status"]});
        }
        out.note = "Retry with a larger budget to see the source.".into();
    }
}

fn checked_budget(
    name: &str,
    tokens: usize,
    chars: usize,
    bytes: usize,
) -> Result<TokenBudget, String> {
    if !(256..=MAX_PAYLOAD_CHARS).contains(&chars) || !(512..=MAX_PAYLOAD_BYTES).contains(&bytes) {
        return Err("expected max_payload_chars 256–64000 and max_payload_bytes 512–128000".into());
    }
    TokenBudget::parse(name, tokens)
}

fn fit_response(
    out: Evidence,
    budget: TokenBudget,
    chars: usize,
    bytes: usize,
) -> Result<Json<Evidence>, String> {
    if budget.fits(&out, chars, bytes)? {
        Ok(Json(out))
    } else {
        Err("increase response budget to fit a complete evidence reference".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structured_blocks_are_whole_and_unicode_offsets_round_trip() {
        let md = "# 日本語\n\n先頭の文。\n\n## 表\n\n|列|列|\n|---|---|\n|Atlas|42|\n\n~~~rs\nfn main() {\n    demo()\n}\n~~~\n\ntail";
        let blocks = crate::content::evidence_chunks(md, false);
        assert_eq!(blocks.len(), 4);
        for block in &blocks {
            assert_eq!(
                md.chars()
                    .skip(block.char_start)
                    .take(block.char_end - block.char_start)
                    .collect::<String>(),
                block.text
            );
        }
        assert_eq!(blocks[1].heading_path, ["日本語", "表"]);
        assert!(blocks[1].text.ends_with("|Atlas|42|"));
        assert!(blocks[2].text.starts_with("~~~rs") && blocks[2].text.ends_with("~~~"));
        assert_eq!(best_block(&blocks, "Atlas"), Some(1));
        assert_eq!(best_block(&blocks, "unknown"), None);
        assert_eq!(crate::content::evidence_chunks(md, true).len(), 3);
    }
    #[test]
    fn no_dom_guess_or_oversized_snippet_from_modified_html() {
        for header in ["max-snippet:10", "nosnippet", "noindex", "none"] {
            let parsed = citation(
                Selection::html(),
                "<p>Atlas</p>".into(),
                Some(header.into()),
                "https://example.com/".into(),
                SelectionGoal::Match("Atlas".into()),
            );
            assert!(matches!(parsed, Err("restricted")));
        }
        for body in [
            "<article><p>Atlas <b>index</b></p></article>",
            "<article><p>Atlas report</p><p>Atlas report</p></article>",
        ] {
            let parsed = citation(
                Selection::html(),
                body.into(),
                None,
                "https://example.com/".into(),
                SelectionGoal::Match("Atlas".into()),
            )
            .unwrap();
            assert_eq!(parsed.citations[0].excerpt["dom_path"], Value::Null);
        }
    }
    #[test]
    fn scoped_snippet_withdrawal_also_hides_adjacent_text() {
        let body = "<article><p>Atlas release</p><p data-nosnippet>Confidential</p></article>";
        let parsed = citation(
            Selection::html(),
            body.into(),
            None,
            "https://example.com/".into(),
            SelectionGoal::Match("Atlas".into()),
        );
        assert!(matches!(parsed, Err("restricted")));
    }
    #[test]
    fn session_log_has_both_lifetime_and_count_limits() {
        let mut ledger = Ledger::default();
        let receipt = Receipt {
            owner: "reader".into(),
            id: "gone".into(),
            url: "https://example.com".into(),
            version: Version {
                resolved: String::new(),
                source: None,
                document: String::new(),
                markdown: String::new(),
                position: 0,
                excerpt: String::new(),
            },
            issued: Instant::now() - TTL,
            retrieved_at: String::new(),
            indexed_at: None,
        };
        ledger.insert(receipt.clone());
        assert!(ledger.find("reader", "gone").is_err());
        for i in 0..=RETAIN {
            ledger.insert(Receipt {
                id: i.to_string(),
                issued: Instant::now(),
                ..receipt.clone()
            });
        }
        assert!(ledger.find("reader", "0").is_err());
        assert!(ledger.find("reader", "1").is_ok());
        assert!(ledger.find("other", "1").is_err());
    }
}
