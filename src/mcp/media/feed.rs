// SPDX-License-Identifier: AGPL-3.0-or-later
//! Feed metadata shared by explicit reads, research and theme discovery.
//! Links and item IDs are untrusted references, never additional requests.
use super::*;
use chrono::{DateTime, FixedOffset};
use quick_xml::{
    events::{BytesStart, Event},
    name::{Namespace, ResolveResult::Bound},
};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(in crate::mcp) struct Record {
    pub title: String,
    pub url: Option<String>,
    pub published: String,
    pub updated: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    // Only a separate, explicitly selected research source can use excerpts.
    #[serde(skip)]
    pub summary: String,
    #[serde(skip)]
    pub(super) rebased: bool,
}

pub(in crate::mcp) struct Listing {
    pub entries: Vec<Record>,
    pub deleted: usize,
    pub has_more: bool,
    // RSS 1.0 bookmarks do not expand the crawler's existing discovery set.
    pub rdf: bool,
}

fn language(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()
        && value.len() <= 35
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-'))
    .then(|| value.to_ascii_lowercase())
}

fn entry_id(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
        return None;
    }
    if let Ok(url) = Url::parse(value)
        && (crate::network::url_has_credentials(&url)
            || matches!(url.scheme(), "http" | "https") && source_url(value).is_none())
    {
        return None;
    }
    Some(value.to_owned())
}

pub(in crate::mcp) fn parse(kind: SourceKind, body: &str, base: &Url) -> Result<Listing, String> {
    if matches!(kind, SourceKind::JsonFeed) {
        let feed: Value = serde_json::from_str(body).map_err(|_| "invalid JSON Feed")?;
        let items = feed
            .get("items")
            .and_then(Value::as_array)
            .ok_or("invalid JSON Feed")?;
        let entries = items
            .iter()
            .take(ROW_CAP + 1)
            .map(|item| {
                let field = |name: &str| item[name].as_str().unwrap_or_default();
                Record {
                    url: source_url(field("url")).map(String::from),
                    title: field("title").to_owned(),
                    published: field("date_published").to_owned(),
                    updated: field("date_modified").to_owned(),
                    entry_id: entry_id(field("id")),
                    language: language(field("language"))
                        .or_else(|| language(feed["language"].as_str()?)),
                    summary: field("summary").to_owned(),
                    rebased: false,
                }
            })
            .collect();
        return Ok(Listing {
            entries,
            deleted: 0,
            has_more: items.len() > ROW_CAP || feed["next_url"].is_string(),
            rdf: false,
        });
    }
    xml(body, base).map_err(|_| "invalid RSS or Atom XML".to_owned())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Entry {
    title: String,
    #[serde(rename = "link")]
    links: Vec<Link>,
    #[serde(rename = "pubDate", alias = "published")]
    published: String,
    date: String,
    updated: String,
    id: String,
    guid: String,
    #[serde(rename = "@about")]
    about: String,
    #[serde(rename = "@xml:lang")]
    lang: String,
    #[serde(rename = "@xml:base")]
    base: Option<String>,
    summary: Summary,
    description: Summary,
}

// Nested XHTML must not break an otherwise valid feed. Only plain text or
// escaped markup in a summary is available for a bounded excerpt.
#[derive(Deserialize, Default)]
struct Summary {
    #[serde(default, rename = "$text")]
    text: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Link {
    #[serde(rename = "@href", alias = "$text")]
    href: String,
    #[serde(rename = "@rel")]
    rel: String,
    #[serde(rename = "@xml:base")]
    base: Option<String>,
}

fn joined(base: &Url, reference: &str) -> Option<Url> {
    if reference.len() > 4096 {
        return None;
    }
    let url = base.join(reference.trim()).ok()?;
    source_url(url.as_str())
}

impl Entry {
    fn into_record(self, base: &Url, root: Option<&Url>, rdf: bool) -> Record {
        let mut rebased = false;
        let url = self
            .links
            .iter()
            .find(|link| {
                matches!(link.rel.as_str(), "" | "alternate") && !link.href.trim().is_empty()
            })
            .and_then(|link| {
                let mut target = root?.clone();
                for relative in [self.base.as_deref(), link.base.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    target = joined(&target, relative)?;
                }
                let resolved = joined(&target, &link.href)?;
                rebased = target != *base && joined(base, &link.href).as_ref() != Some(&resolved);
                Some(String::from(resolved))
            });
        Record {
            url,
            rebased,
            title: self.title,
            published: if self.published.is_empty() && rdf {
                self.date
            } else {
                self.published
            },
            updated: self.updated,
            entry_id: entry_id(&self.id)
                .or_else(|| entry_id(&self.guid))
                .or_else(|| entry_id(&self.about)),
            language: language(&self.lang),
            summary: if self.summary.text.is_empty() {
                self.description.text
            } else {
                self.summary.text
            },
        }
    }
}

fn attribute(tag: &BytesStart<'_>, name: &str) -> Option<String> {
    let value = tag.try_get_attribute(name).ok()??;
    Some(
        value
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .ok()?
            .into_owned(),
    )
}

const TOMBSTONES: &str = "http://purl.org/atompub/tombstones/1.0";

/// Read direct children independently. Atom can interleave entries, links and
/// RFC 6721 tombstones, and an embedded fragment must never withdraw a post.
fn xml(body: &str, base: &Url) -> Result<Listing, ()> {
    let body = body.trim_start_matches('\u{feff}');
    let mut reader = quick_xml::NsReader::from_str(body);
    reader.config_mut().expand_empty_elements = true;
    let mut entries = Vec::new();
    let mut removed = BTreeMap::new();
    let mut default_lang = None;
    let mut xml_base = Some(base.clone());
    let mut has_more = false;
    let mut root = None;
    let mut channel = false;
    let mut closed = false;
    loop {
        let start = reader.buffer_position() as usize;
        let (ns, event) = reader.read_resolved_event().map_err(|_| ())?;
        match event {
            Event::Start(tag) if root.is_none() => {
                let name = tag.local_name();
                if !matches!(name.as_ref(), "feed" | "rss" | "RDF") {
                    return Err(());
                }
                root = Some(name.as_ref().to_owned());
                if let Some(relative) = attribute(&tag, "xml:base") {
                    xml_base = joined(base, &relative);
                }
                default_lang = attribute(&tag, "xml:lang").and_then(|v| language(&v));
            }
            Event::Start(tag) => {
                if closed {
                    return Err(());
                }
                let name = tag.local_name();
                let item = match (root.as_deref(), channel, name.as_ref()) {
                    (Some("rss"), false, "channel") => {
                        if let Some(relative) = attribute(&tag, "xml:base") {
                            xml_base = xml_base.and_then(|url| joined(&url, &relative));
                        }
                        channel = true;
                        continue;
                    }
                    (Some("rss"), true, "item") | (Some("feed"), false, "entry") => true,
                    (Some("RDF"), false, "item") => {
                        ns == Bound(Namespace("http://purl.org/rss/1.0/"))
                    }
                    (Some("feed"), false, "deleted-entry")
                        if ns == Bound(Namespace(TOMBSTONES)) =>
                    {
                        if let Some(id) = attribute(&tag, "ref").and_then(|s| entry_id(&s))
                            && let Some(when) = attribute(&tag, "when")
                                .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                        {
                            let previous = removed.entry(id).or_insert(when);
                            *previous = (*previous).max(when);
                        }
                        false
                    }
                    (_, _, "link") => {
                        has_more |= attribute(&tag, "rel").as_deref() == Some("next");
                        false
                    }
                    _ => false,
                };
                let span = reader.read_to_end(tag.name()).map_err(|_| ())?;
                if item {
                    if entries.len() <= ROW_CAP {
                        let raw = &body[start..reader.buffer_position() as usize];
                        let parsed: Entry = quick_xml::de::from_str(raw).map_err(|_| ())?;
                        entries.push(parsed.into_record(
                            base,
                            xml_base.as_ref(),
                            root.as_deref() == Some("RDF"),
                        ));
                    } else {
                        has_more = true;
                    }
                } else if channel && name.as_ref() == "language" {
                    default_lang = language(&body[span.start as usize..span.end as usize]);
                }
            }
            Event::End(_) if channel => channel = false,
            Event::End(_) => closed = true,
            Event::DocType(_) => return Err(()),
            Event::Eof if closed => break,
            Event::Eof => return Err(()),
            _ => {}
        }
    }
    for entry in &mut entries {
        if entry.language.is_none() {
            entry.language.clone_from(&default_lang);
        }
    }
    entries.retain(|entry| {
        let Some(when) = entry.entry_id.as_ref().and_then(|id| removed.get(id)) else {
            return true;
        };
        DateTime::<FixedOffset>::parse_from_rfc3339(&entry.updated).is_ok_and(|date| date > *when)
    });
    // An update newer than the withdrawal restores the entry.
    for id in entries.iter().filter_map(|entry| entry.entry_id.as_ref()) {
        removed.remove(id);
    }
    Ok(Listing {
        has_more: has_more || entries.len() > ROW_CAP,
        deleted: removed.len(),
        entries,
        rdf: root.as_deref() == Some("RDF"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_qualified_feed_level_tombstones_with_valid_dates_withdraw_entries() {
        let url = Url::parse("https://example.org/feed").unwrap();
        let body = r#"<feed xmlns:d="http://purl.org/atompub/tombstones/1.0" xmlns:other="https://example.org/other">
            <other:deleted-entry ref="a" when="2026-07-01T00:00:00Z"/>
            <d:deleted-entry ref="a" when="invalid"/>
            <entry><id>a</id><link href="/a"/><content><d:deleted-entry ref="a" when="2026-07-01T00:00:00Z"/></content></entry>
            <d:deleted-entry ref="b" when="2026-07-01T00:00:00Z"/>
            <entry><id>b</id><link href="/b"/><updated>2026-07-01T00:00:00Z</updated></entry>
            <entry><id>https://example.org/id?token=hidden</id><link href="http://127.0.0.1/local"/></entry>
        </feed>"#;
        let rows = feed_entries(body, &url).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].entry_id.as_deref(), Some("a"));
        assert!(rows[1].url.is_none());
        assert!(rows[1].entry_id.is_none());
        assert!(!json!(rows).to_string().contains("hidden"));
    }

    #[test]
    fn bookmarks_never_expand_a_theme_crawl_and_non_feed_rdf_is_not_classified() {
        let base = Url::parse("https://reader.example/rss").unwrap();
        let rdf = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/">
        <item><link>https://example.org/doc</link></item></rdf:RDF>"#;
        assert!(feed_entries(rdf, &base).is_err());
        assert!(
            crate::content::feed_kind(&rdf.replace("http://purl.org/rss/1.0/", "urn:other"), "")
                .is_none()
        );
    }
    #[test]
    fn nested_summaries_leave_metadata_readable_and_resolve_the_advertised_base() {
        let base = Url::parse("https://example.org/catalog.xml").unwrap();
        let xml = r#"<feed xml:base="/docs/">
        <entry xml:base="releases/"><title>Rust guide</title>
        <link href="rust" xml:base="2026/"/>
        <summary type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml"><p>hidden-canary</p></div></summary>
        </entry>
        <entry xml:base="http://127.0.0.1/"><link href="blocked"/></entry>
        </feed>"#;
        let page = feed_rows(SourceKind::Atom, xml, &base, 0, 10).unwrap();
        assert_eq!(
            page.data[0]["url"],
            "https://example.org/docs/releases/2026/rust"
        );
        assert_eq!(page.data[0]["title"], "Rust guide");
        assert!(!format!("{:?}", page.data).contains("hidden-canary"));
        assert!(page.data[1]["url"].is_null());
        assert!(
            feed_entries(xml, &base)
                .unwrap()
                .iter()
                .all(|row| row.url.is_none())
        );
    }
}
