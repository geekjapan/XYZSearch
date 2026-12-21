// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read known article fields from data scripts only. A public marker, page
//! identity, a visible heading and a matching excerpt must agree.

use std::time::{Duration, Instant};

use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use url::Url;

use super::{BodySource, Selection};
use crate::content::{normalise, readable, readable_text, visibility};

const MAX_SCRIPT: usize = 256 * 1024;
const MAX_TOTAL: usize = 512 * 1024;
const MAX_NODES: usize = 8192;
const MAX_SCRIPTS: usize = 32;
const MAX_TIME: Duration = Duration::from_millis(50);

pub(crate) fn restricted(value: &Value) -> bool {
    ["isAccessibleForFree", "isPublic"]
        .iter()
        .any(|key| value.get(key).is_some_and(|v| v != true))
        || [
            "requiresLogin",
            "requiresAuth",
            "isPrivate",
            "paywalled",
            "private",
        ]
        .iter()
        .any(|key| value.get(key).is_some_and(|v| v != false))
        || value.get("visibility").is_some_and(|v| v != "public")
        || value
            .get("status")
            .is_some_and(|v| matches!(v.as_str(), Some("private" | "draft" | "restricted")))
}

pub(crate) fn article_type(value: &Value) -> bool {
    matches!(
        value.get("@type").and_then(Value::as_str),
        Some("Article" | "TechArticle" | "NewsArticle" | "BlogPosting" | "ScholarlyArticle")
    )
}

pub(crate) struct JsonScripts {
    bytes: usize,
    nodes: usize,
    deadline: Instant,
}

impl JsonScripts {
    pub(crate) fn new() -> Self {
        Self {
            bytes: MAX_TOTAL,
            nodes: MAX_NODES,
            deadline: Instant::now() + MAX_TIME,
        }
    }

    pub(crate) fn parse(&mut self, text: &str) -> Option<Value> {
        self.bytes = self.bytes.checked_sub(text.len())?;
        if text.len() > MAX_SCRIPT || Instant::now() >= self.deadline {
            return None;
        }
        crate::content::document::embedded_json(text, &mut self.nodes, self.deadline)
    }
}

fn same_page(url: &Url, value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 4096
        && url.join(value).is_ok_and(|target| target == *url)
}

struct Evidence<'a> {
    url: &'a Url,
    heading: String,
    excerpt: String,
}

impl Evidence<'_> {
    fn verify(&self, node: &Value, source: BodySource) -> Option<Selection> {
        if restricted(node) || !same_page(self.url, node.get("url")?.as_str()?) {
            return None;
        }
        let (title, body) = if source == BodySource::JsonLd {
            if !article_type(node) || node.get("isAccessibleForFree")? != true {
                return None;
            }
            ("headline", "articleBody")
        } else {
            if node.get("visibility")? != "public" || node.get("status")? != "published" {
                return None;
            }
            ("title", "body")
        };
        let title = normalise(node.get(title)?.as_str()?);
        let body = visibility::prose(node.get(body)?.as_str()?.trim());
        if title != self.heading
            || body.contains('<')
            || body.len() > 128 * 1024
            || !normalise(&body).starts_with(&self.excerpt)
            || body.chars().filter(|c| !c.is_whitespace()).count() < 64
        {
            return None;
        }
        Some(Selection {
            article: Some(format!("# {title}\n\n{body}")),
            ..Selection::new(source)
        })
    }

    fn read(
        &self,
        kind: BodySource,
        data: &Value,
        budget: &mut JsonScripts,
        selected: &mut Option<Selection>,
    ) -> Option<()> {
        use BodySource::*;
        if restricted(data) {
            return None;
        }
        let mut consider = |node: &Value| {
            let candidate = self.verify(node, kind)?;
            if let Some(current) = selected.as_ref() {
                if current.article != candidate.article {
                    return None;
                }
            } else {
                *selected = Some(candidate);
            }
            Some(())
        };
        match kind {
            JsonLd => {
                let items = data.get("@graph").unwrap_or(data);
                let nodes = items
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(items));
                if nodes.len() > 32 {
                    return None;
                }
                for node in nodes.iter().filter(|node| article_type(node)) {
                    if node
                        .get("url")
                        .and_then(Value::as_str)
                        .is_some_and(|url| same_page(self.url, url))
                    {
                        consider(node)?;
                    }
                }
                Some(())
            }
            NextJs => {
                let props = data.get("props")?;
                let page = props.get("pageProps")?;
                if restricted(props) || restricted(page) {
                    return None;
                }
                consider(page.get("article")?)
            }
            Nuxt => {
                let article = nuxt_article(data)?;
                consider(&article)
            }
            SvelteKit => {
                if data.get("status")? != 200 {
                    return None;
                }
                let page = budget.parse(data.get("body")?.as_str()?)?;
                if restricted(&page) {
                    return None;
                }
                consider(page.get("article")?)
            }
            _ => None,
        }
    }
}

// Nuxt's serialized table indexes are untrusted. Follow only the fixed
// data → article → scalar path and never expand the rest of the graph.
fn nuxt_article(data: &Value) -> Option<Value> {
    if let Some(table) = data.as_array() {
        let at = |v: &Value| table.get(usize::try_from(v.as_u64()?).ok()?);
        let root = table.first()?;
        let page = at(root.get("data")?)?;
        let scalar_fields = |node: &Value| {
            let mut fields = serde_json::Map::new();
            for key in [
                "url",
                "title",
                "body",
                "visibility",
                "status",
                "isAccessibleForFree",
                "isPublic",
                "requiresLogin",
                "requiresAuth",
                "isPrivate",
                "paywalled",
                "private",
            ] {
                let Some(index) = node.get(key) else {
                    continue;
                };
                let value = at(index)?;
                if value.is_array() || value.is_object() {
                    return None;
                }
                fields.insert(key.to_owned(), value.clone());
            }
            Some(Value::Object(fields))
        };
        if restricted(&scalar_fields(root)?) || restricted(&scalar_fields(page)?) {
            return None;
        }
        scalar_fields(at(page.get("article")?)?)
    } else {
        let page = data.get("data")?;
        if restricted(page) {
            return None;
        }
        page.get("article").cloned()
    }
}

pub(super) fn article(html: &Html, url: &Url) -> Option<Selection> {
    let mut budget = JsonScripts::new();
    let region =
        crate::content::main_container(html).or_else(|| crate::content::body_element(html))?;
    let first = |css: &str| {
        region
            .select(&Selector::parse(css).ok()?)
            .take(64)
            .find(|el| readable(*el))
            .map(readable_text)
    };
    let evidence = Evidence {
        url,
        heading: first("h1")?,
        excerpt: first("p")?,
    };
    if evidence.heading.is_empty()
        || evidence.heading.len() > 1024
        || evidence.excerpt.chars().count() < 16
    {
        return None;
    }
    let selector = Selector::parse("script[type]").ok()?;
    let mut scripts = Vec::new();
    for (index, el) in html.select(&selector).enumerate() {
        if index >= MAX_SCRIPTS || Instant::now() >= budget.deadline {
            return None;
        }
        if let Some(kind) = script_kind(el, url) {
            scripts.push((kind, el));
        }
    }
    let mut selected = None;
    scripts.sort_by_key(|(kind, _)| *kind != BodySource::JsonLd);
    for (kind, el) in scripts {
        if Instant::now() >= budget.deadline {
            return None;
        }
        let text = el.text().next()?;
        let data = budget.parse(text)?;
        evidence.read(kind, &data, &mut budget, &mut selected)?;
    }
    selected.filter(|_| Instant::now() < budget.deadline)
}

fn script_kind(el: ElementRef<'_>, url: &Url) -> Option<BodySource> {
    if !visibility::displayed(el) || el.attr("src").is_some() {
        return None;
    }
    match el
        .attr("type")?
        .split(';')
        .next()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "application/ld+json" => Some(BodySource::JsonLd),
        "application/json" if el.attr("id") == Some("__NEXT_DATA__") => Some(BodySource::NextJs),
        "application/json" if el.attr("id") == Some("__NUXT_DATA__") => Some(BodySource::Nuxt),
        "application/json"
            if el.attr("data-sveltekit-fetched").is_some()
                && same_page(url, el.attr("data-url")?) =>
        {
            Some(BodySource::SvelteKit)
        }
        _ => None,
    }
}
