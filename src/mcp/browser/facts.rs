// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded evidence extracted from the current browser DOM.

use rmcp::schemars::{self, JsonSchema};
use scraper::{ElementRef, Html, Selector};
use serde::Serialize;
use serde_json::Value;

#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Title,
    Heading,
    Product,
    Price,
    Date,
    Row,
    Passage,
}

#[derive(Clone, Debug)]
pub(crate) struct Fact {
    pub kind: Kind,
    pub text: String,
}

fn visible(element: ElementRef<'_>) -> bool {
    std::iter::once(element)
        .chain(element.ancestors().filter_map(ElementRef::wrap))
        .enumerate()
        .all(|(depth, el)| {
            depth < 64
                && !matches!(
                    el.value().name(),
                    "script" | "style" | "noscript" | "template" | "nav" | "footer" | "aside"
                )
                && el.attr("hidden").is_none()
                && !el
                    .attr("aria-hidden")
                    .is_some_and(|s| s.eq_ignore_ascii_case("true"))
                && !matches!(
                    el.attr("role"),
                    Some("navigation" | "banner" | "contentinfo")
                )
                && !el.attr("style").is_some_and(|style| {
                    if style.len() > 4096 {
                        return true;
                    }
                    let style = style.replace(char::is_whitespace, "").to_ascii_lowercase();
                    style.contains("display:none") || style.contains("visibility:hidden")
                })
        })
}

fn field(kind: Kind, el: ElementRef<'_>) -> String {
    if matches!(kind, Kind::Date | Kind::Price)
        && let Some(value) = el.attr("content").or_else(|| el.attr("datetime"))
    {
        return value.to_owned();
    }
    let mut text = String::new();
    for node in el.descendants().take(1024) {
        if let Some(value) = node.value().as_text()
            && node
                .parent()
                .and_then(ElementRef::wrap)
                .is_some_and(visible)
        {
            text.extend(value.chars().take(4096));
        } else if let Some(child) = ElementRef::wrap(node)
            && matches!(child.value().name(), "th" | "td" | "br")
        {
            text.push(' ');
        }
        if text.len() > 4096 {
            break;
        }
    }
    // A catalog may abbreviate the anchor but keep the full name in its tooltip.
    if kind == Kind::Product {
        let short = crate::content::normalise(&text);
        if let Some(prefix) = short
            .strip_suffix("...")
            .or_else(|| short.strip_suffix('…'))
            && !prefix.trim().is_empty()
            && let Some(full) = el
                .descendants()
                .take(32)
                .filter_map(ElementRef::wrap)
                .filter(|a| a.value().name() == "a" && visible(*a))
                .filter_map(|a| a.attr("title"))
                .find(|title| title.starts_with(prefix))
        {
            return full.to_owned();
        }
    }
    text
}

fn fact(kind: Kind, value: &str) -> Option<Fact> {
    let text = crate::content::normalise(value);
    if text.is_empty() || (kind == Kind::Price && !text.chars().any(|c| c.is_ascii_digit())) {
        return None;
    }
    if text.chars().count() > 400 {
        return (kind == Kind::Passage).then(|| Fact {
            kind,
            text: text.chars().take(400).collect(),
        });
    }
    Some(Fact { kind, text })
}

pub(super) fn extract(document: &Html) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(date) = crate::content::page_published(document) {
        facts.extend(fact(Kind::Date, &date));
    }
    for (kind, css, limit) in [
        (Kind::Heading, "h1", 4),
        (
            Kind::Product,
            r#"
            :is([itemtype$='/Product'],[itemtype$='/Book']) [itemprop~='name'],
            :is(.product_pod,.product-card,.product-item,.product,.book-card) :is(h2,h3,h4),
            .product-title,.product-name,.book-title"#,
            32,
        ),
        (
            Kind::Price,
            "[itemprop~='price'],.price,.product-price,.price_color",
            32,
        ),
        (Kind::Date, "time,[itemprop~='datePublished']", 8),
        (Kind::Row, "table tr", 16),
        (
            Kind::Passage,
            "p:not(.price_color,.price,.product-price),blockquote,dd",
            32,
        ),
    ] {
        let selector = Selector::parse(css).unwrap();
        for el in document
            .select(&selector)
            .take(128)
            .filter(|el| visible(*el))
        {
            if let Some(value) = fact(kind, &field(kind, el))
                && !facts.iter().any(|f| f.kind == kind && f.text == value.text)
            {
                facts.push(value);
                if facts.iter().filter(|f| f.kind == kind).count() >= limit {
                    break;
                }
            }
        }
    }
    schema_fallback(document, &mut facts);
    facts
}

// Keep the visible catalog order when JSON-LD describes a different list.
fn schema_fallback(document: &Html, facts: &mut Vec<Fact>) {
    let missing = |kind| !facts.iter().any(|f| f.kind == kind);
    let (names, prices, dates) = (
        missing(Kind::Product),
        missing(Kind::Price),
        missing(Kind::Date),
    );
    if !(names || prices || dates) {
        return;
    }
    let blocks = Selector::parse("script[type='application/ld+json']").unwrap();
    let max = facts.len() + 32;
    for script in document.select(&blocks).take(8) {
        let raw = script.text().collect::<String>();
        if raw.len() > 128 * 1024 {
            continue;
        }
        let Ok(root) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let body = root.get("@graph").unwrap_or(&root);
        let nodes = body
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(body));
        for node in nodes.iter().take(32) {
            if facts.len() >= max {
                return;
            }
            if dates && let Some(value) = node["datePublished"].as_str() {
                facts.extend(fact(Kind::Date, value));
            }
            if !matches!(node["@type"].as_str(), Some("Product" | "Book")) {
                continue;
            }
            if names && let Some(value) = node["name"].as_str() {
                facts.extend(fact(Kind::Product, value));
            }
            if prices {
                match &node["offers"]["price"] {
                    Value::String(value) => facts.extend(fact(Kind::Price, value)),
                    Value::Number(value) => facts.extend(fact(Kind::Price, &value.to_string())),
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_abbreviated_names_only_when_the_visible_prefix_matches() {
        let page = Html::parse_document(
            r#"<article class="product">
          <h3><a title="Around the world">Around ...</a></h3>
          <h3><a title="Other">Space…</a></h3></article>"#,
        );
        let names = extract(&page);
        assert_eq!(names[0].text, "Around the world");
        assert_eq!(names[1].text, "Space…");
    }

    #[test]
    fn catalog_keeps_visible_names_in_order() {
        let page = Html::parse_document(
            r#"
            <nav><h1>広告</h1></nav><h1 content="ignore">新刊</h1>
            <article class="product_pod" hidden><h3><a>売切</a></h3></article>
            <article class="product_pod"><h3 datetime="ignore"><a>旅の<span>記録</span><script>ignored</script></a></h3>
                <p class="price_color">¥1,000</p></article>
            <div class="product-card"><h2>Second <b>book</b></h2></div>
            <p aria-hidden="true">secret</p><p>Available <i style="display: none">no</i>now</p>
            <table><tr content="ignore"><td>著者</td><td>青木</td></tr></table>"#,
        );
        let facts = extract(&page);
        let values = |kind| {
            facts
                .iter()
                .filter(|f| f.kind == kind)
                .map(|f| f.text.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(values(Kind::Heading), ["新刊"]);
        assert_eq!(values(Kind::Product), ["旅の記録", "Second book"]);
        assert_eq!(values(Kind::Price), ["¥1,000"]);
        assert_eq!(values(Kind::Row), ["著者 青木"]);
        assert_eq!(values(Kind::Passage), ["Available now"]);
    }

    #[test]
    fn long_passages_are_bounded_on_character_boundaries() {
        let long = "旅".repeat(401);
        let page = Html::parse_document(&format!("<p>{long}</p><h1>{long}</h1>"));
        let facts = extract(&page);
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].kind, Kind::Passage);
        assert_eq!(facts[0].text, "旅".repeat(400));
    }

    #[test]
    fn metadata_and_schema_provide_typed_fields() {
        let page = Html::parse_document(
            r#"
            <meta property="article:published_time" content="2025-06-09">
            <script type="application/ld+json">{"@type":"WebSite","name":"Not a book"}</script>
            <script type="application/ld+json">{"@graph":[
              {"@type":"Book","name":"夜の星","offers":{"price":"1200"}}
            ]}</script>"#,
        );
        let facts = extract(&page);
        assert_eq!(facts.len(), 3);
        for (kind, value) in [
            (Kind::Product, "夜の星"),
            (Kind::Price, "1200"),
            (Kind::Date, "2025-06-09"),
        ] {
            assert!(facts.iter().any(|f| f.kind == kind && f.text == value));
        }
    }

    #[test]
    fn visible_product_data_precedes_machine_readable_hints() {
        let page = Html::parse_document(
            r#"
            <script type="application/ld+json">{"@type":"Product","name":"Other"}</script>
            <div itemscope itemtype="https://schema.org/Product"><b itemprop="name">Example</b></div>
            <time datetime="2026-03-04">March 4</time>"#,
        );
        let facts = extract(&page);
        assert_eq!(facts.len(), 2);
        assert!(
            facts
                .iter()
                .any(|f| f.kind == Kind::Product && f.text == "Example")
        );
        assert!(
            facts
                .iter()
                .any(|f| f.kind == Kind::Date && f.text == "2026-03-04")
        );
    }
}
