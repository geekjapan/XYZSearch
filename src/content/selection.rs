// SPDX-License-Identifier: AGPL-3.0-or-later
//! Choose a readable representation of the checked response. This module
//! never follows links or runs a page script.

use std::sync::LazyLock;

use rmcp::schemars::{self, JsonSchema};
use scraper::{ElementRef, Html};
use serde::{Deserialize, Serialize};
use url::Url;

use super::{Layout, Visibility};

mod embedded;
pub(crate) use embedded::{JsonScripts, article_type, restricted};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BodySource {
    Html,
    Browser,
    Markdown,
    JsonLd,
    NextJs,
    Nuxt,
    SvelteKit,
}

/// The bytes belong to the fetch result. Only a verified embedded article
/// needs additional text kept alongside them.
#[derive(Default)]
pub struct Selection {
    pub(crate) source: Option<BodySource>,
    layout: Option<Layout>,
    article: Option<String>,
}

impl Selection {
    pub(crate) fn html() -> Self {
        Self::new(BodySource::Html)
    }

    fn new(source: BodySource) -> Self {
        Self {
            source: Some(source),
            ..Self::default()
        }
    }

    pub(crate) fn browser(layout: Option<Layout>) -> Self {
        Self {
            layout,
            ..Self::new(BodySource::Browser)
        }
    }

    pub(crate) fn response(media_type: &str, url: &Url, body: &str) -> Self {
        if matches!(media_type, "text/html" | "application/xhtml+xml")
            || mixed_markup(media_type, body)
        {
            return Self::html();
        }
        if direct_markdown(media_type, url, body) {
            return Self::new(BodySource::Markdown);
        }
        Self::default()
    }

    pub(crate) fn parse<'a>(&'a self, raw: &'a str) -> Result<Page<'a>, String> {
        if self.source == Some(BodySource::Markdown) {
            return Ok(Page {
                html: Html::parse_document(""),
                visibility: None,
                text: Some(raw),
            });
        }
        let (html, visibility) = super::parse_snapshot(raw, self.layout.as_ref())?;
        Ok(Page {
            html,
            visibility: self.source.map(|_| visibility),
            text: self.article.as_deref(),
        })
    }
}

pub(crate) struct Page<'a> {
    pub(crate) html: Html,
    pub(crate) visibility: Option<Visibility>,
    pub(crate) text: Option<&'a str>,
}

impl Page<'_> {
    pub(crate) fn text(&self, max: usize) -> String {
        self.text.map_or_else(
            || super::main_text_limited(&self.html, max),
            |text| super::truncate(text, max),
        )
    }

    pub(crate) fn markdown(&self, base: Option<&Url>, max: usize) -> (String, bool) {
        if let Some(text) = self.text {
            let doc = super::render_document("text/markdown", text, max);
            return (doc.markdown, doc.truncated);
        }
        super::main_markdown_limited(&self.html, base, max)
    }
}

/// Markdown can include raw HTML. Treat potentially hidden subtrees as
/// markup while leaving fenced examples and type parameters intact.
fn mixed_markup(media_type: &str, body: &str) -> bool {
    if !matches!(
        media_type,
        "text/plain" | "text/markdown" | "text/x-markdown"
    ) || !body.contains('<')
    {
        return false;
    }
    static MARKUP: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)<(?:!--|!doctype|(?:script|style|noscript|template|html|head|body|form|input|dialog|details|meta)\b|[a-z][a-z0-9-]*(?:\s|$))").unwrap()
    });
    let mut fence = None;
    for line in body.lines() {
        if let Some(marker) = fence {
            if super::closes_fence(line, marker) {
                fence = None;
            }
        } else if let Some(marker) = super::fence_marker(line) {
            fence = Some(marker);
        } else if MARKUP.is_match(line) {
            return true;
        }
    }
    false
}

fn direct_markdown(media_type: &str, url: &Url, body: &str) -> bool {
    let text = body.trim_start_matches(|c: char| c == '\u{feff}' || c.is_whitespace());
    if text.is_empty() || text.starts_with('<') {
        return false;
    }
    if matches!(media_type, "text/markdown" | "text/x-markdown") {
        return true;
    }
    if media_type != "text/plain" || text.starts_with(['[', '{']) {
        return false;
    }
    let filename = url
        .path()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if filename.ends_with(".md") || filename.ends_with(".mdx") {
        return true;
    }
    let prefix = super::utf8_prefix(text, 4096);
    prefix
        .lines()
        .take(64)
        .any(|line| line.starts_with("# ") || line.starts_with("## "))
}

/// `None` asks the caller to use its already authorized browser, if any.
pub(crate) async fn select(
    url: &Url,
    raw: &mut String,
    can_render: bool,
) -> Result<Option<Selection>, String> {
    static SCRIPT: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("(?i)<script\\b").unwrap());
    static DATA: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new("(?i)application/(ld\\+)?json").unwrap());
    if !SCRIPT.is_match(raw) || (!can_render && !DATA.is_match(raw)) {
        return Ok(Some(Selection::html()));
    }
    let content = std::mem::take(raw);
    let url = url.clone();
    let (content, chosen) = super::run_parser(move || {
        let chosen = automatic(&url, &content)?;
        Ok::<_, String>((content, chosen))
    })
    .await??;
    *raw = content;
    Ok(chosen)
}

fn automatic(url: &Url, raw: &str) -> Result<Option<Selection>, String> {
    let html = super::parse_html(raw)?;
    if sufficient(&html) {
        return Ok(Some(Selection::html()));
    }
    Ok(embedded::article(&html, url))
}

fn sufficient(html: &Html) -> bool {
    let Some(body) = super::main_container(html).or_else(|| super::body_element(html)) else {
        return false;
    };
    let text = super::readable_text(body);
    let chars = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(200)
        .count();
    let mut sections = 0;
    let mut headings = 0;
    let mut paragraphs = 0;
    let mut replies = 0;
    let mut cards = 0;
    let mut items = 0;
    let mut links = 0;
    let mut table_rows = 0;
    let mut code = false;
    let mut example = false;
    let mut product = false;
    let mut price = false;
    let mut priced_row = false;
    for element in super::field_nodes(body)
        .take(4096)
        .filter_map(ElementRef::wrap)
    {
        let class = |name| element.value().classes().any(|item| item == name);
        let has_number = || {
            super::field_nodes(element)
                .take(128)
                .filter_map(|node| node.value().as_text())
                .any(|text| text.chars().take(512).any(|c| c.is_ascii_digit()))
        };
        match element.value().name() {
            "article" => cards += 1,
            "section" => sections += 1,
            "h1" | "h2" | "h3" => headings += 1,
            "p" => paragraphs += 1,
            "pre" | "code" => {
                code = true;
                example |= super::field_nodes(element)
                    .take(128)
                    .filter_map(|node| node.value().as_text())
                    .any(|text| !text.trim().is_empty());
            }
            "li" => items += 1,
            "a" if element.attr("href").is_some() => links += 1,
            "tr" => {
                table_rows += 1;
                priced_row |= has_number();
            }
            _ => {}
        }
        replies += usize::from(class("reply") || class("comment") || class("post"));
        if class("card") && element.value().name() != "article" {
            cards += 1;
        }
        product |= class("product")
            || element
                .attr("itemtype")
                .is_some_and(|t| t.ends_with("/Product"));
        if class("price") || element.attr("itemprop") == Some("price") {
            price |= has_number();
        }
    }
    if product {
        return headings > 0 && (price || (table_rows >= 2 && priced_row));
    }
    if code {
        return example && chars >= 24 && headings > 0;
    }
    if replies > 0 {
        return replies >= 2 && chars >= 40;
    }
    if cards > 1 {
        return links >= 2 && chars >= 20;
    }
    if items >= 3 && links >= 3 {
        return chars >= 18;
    }
    if sections >= 2 {
        return headings >= 2 && paragraphs >= 2 && chars >= 50;
    }
    chars >= 200 || (paragraphs > 0 && headings > 0 && chars >= 64)
}

#[cfg(test)]
mod tests;
