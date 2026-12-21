// SPDX-License-Identifier: AGPL-3.0-or-later
//! Convert a trusted operator's approved inputs to the narrow set of fields
//! permitted on disk. Header strings never enter the serializable type.
use chrono::{DateTime, Utc};
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rustxng::{
    content, crawl,
    fetch::{self, AccessIssue},
};
use scraper::Html;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::LazyLock};
use url::Url;

use super::{REJECTED, Result};

pub(super) const RECORDS: usize = 8;
pub(super) const BODY_BYTES: usize = 256 * 1024;
const TOTAL_BYTES: usize = 1024 * 1024;
const MAX_TTL_MS: i64 = 30 * 86_400_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    rights: Rights,
    retain_until: String,
    fetched_at: String,
    url: String,
    origin: Origin,
    body: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Origin {
    Http {
        status: u16,
        robots_allowed: bool,
        headers: Vec<(String, String)>,
    },
    Distribution {
        url: String,
        sha256: String,
        media_type: Media,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Rights {
    Owned,
    Licensed,
    PublicDomain,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Source {
    Http,
    Distribution { url: String, sha256: String },
}

#[derive(Copy, Clone, Serialize, Deserialize, PartialEq)]
pub(super) enum Media {
    #[serde(rename = "text/plain")]
    Text,
    #[serde(rename = "text/html")]
    Html,
}

impl Media {
    pub(super) fn mime(self) -> &'static str {
        match self {
            Self::Text => "text/plain",
            Self::Html => "text/html",
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub url: String,
    pub fetched_at: String,
    pub source: Source,
    pub media_type: Media,
    pub body_digest: String,
    rights: Rights,
    retain_until: String,
}

fn utc(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| REJECTED)
}

fn storage_ban(value: &str) -> bool {
    value
        .to_ascii_lowercase()
        .split(|c: char| c.is_ascii_whitespace() || ",;:=".contains(c))
        .any(|part| {
            matches!(
                part,
                "noarchive"
                    | "no-cache"
                    | "no-store"
                    | "private"
                    | "noindex"
                    | "none"
                    | "nosnippet"
                    | "max-snippet"
                    | "unavailable_after"
                    | "nocache"
                    | "noai"
            )
        })
}

fn media(headers: Vec<(String, String)>) -> Result<Media> {
    if headers.len() > 64 {
        return Err(REJECTED);
    }
    let mut map = HeaderMap::new();
    for (key, value) in headers {
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|_| REJECTED)?;
        let key = name.as_str();
        if value.len() > 4096
            || !value.is_ascii()
            || [
                "cookie",
                "auth",
                "key",
                "token",
                "secret",
                "session",
                "signature",
                "csrf",
            ]
            .iter()
            .any(|s| key.contains(s))
            || matches!(
                key,
                "content-range" | "content-encoding" | "transfer-encoding" | "refresh"
            )
            || (matches!(
                key,
                "cache-control" | "pragma" | "x-robots-tag" | "surrogate-control"
            ) && storage_ban(&value))
        {
            return Err(REJECTED);
        }
        map.append(name, HeaderValue::from_str(&value).map_err(|_| REJECTED)?);
    }
    if AccessIssue::challenged(&map) || map.get_all("content-type").iter().count() != 1 {
        return Err(REJECTED);
    }
    let value = map["content-type"]
        .to_str()
        .map_err(|_| REJECTED)?
        .to_ascii_lowercase();
    let mut parts = value.split(';').map(str::trim);
    let mime = parts.next();
    if parts.any(|p| !matches!(p, "charset=utf-8" | "charset=\"utf-8\"")) {
        return Err(REJECTED);
    }
    match mime {
        Some("text/html") => Ok(Media::Html),
        Some("text/plain") => Ok(Media::Text),
        _ => Err(REJECTED),
    }
}

fn public_url(text: &str) -> Result<Url> {
    let url = Url::parse(text).map_err(|_| REJECTED)?;
    if text.len() > 1024
        || sensitive(text)
        || text != url.as_str()
        || !fetch::is_fetchable(&url)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url
            .path()
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        || url
            .path()
            .split('/')
            .any(|s| s.len() > 80 || sensitive_name(s))
        || url.host_str().is_none_or(|h| {
            !h.contains('.')
                || h.ends_with(".local")
                || h.ends_with(".internal")
                || sensitive_name(h)
        })
    {
        return Err(REJECTED);
    }
    Ok(url)
}

fn sensitive_name(value: &str) -> bool {
    value.split(['-', '_', '.']).any(|piece| {
        matches!(
            piece.to_ascii_lowercase().as_str(),
            "key"
                | "apikey"
                | "auth"
                | "authorization"
                | "password"
                | "token"
                | "csrf"
                | "xsrf"
                | "secret"
                | "cookie"
                | "session"
                | "sessionid"
                | "signature"
                | "signed"
                | "bearer"
        )
    })
}

pub(super) fn sensitive(text: &str) -> bool {
    static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?ix)
              \b (?: set-cookie | cookie | authorization | pass(?:word|wd)
                   | (?:api[-_]?)?key | (?:access[-_]?|refresh[-_]?)?token
                   | (?:client[-_]?)?secret | csrf | session(?:[-_]?id)? | signature
                   | sig | sid ) ["']? \s* [:=]
            | \b bearer \s+ \S+
            | -----BEGIN [^\n]* PRIVATE \s+ KEY
            | https?:// [^\s/]+ @
            | \b (?:sk-|ghp_|github_pat_|AKIA) [a-z0-9_-]{10,}
            | \b eyJ [a-z0-9_-]+ \. [a-z0-9_-]+ \.
        "#,
        )
        .unwrap()
    });
    PRIVATE.is_match(text)
}

fn markup_allowed(page: &Html, base: &Url) -> bool {
    let directives = crawl::page_directives(page, None);
    if directives.noindex || directives.max_snippet.is_some() {
        return false;
    }
    for element in page.tree.nodes().filter_map(scraper::ElementRef::wrap) {
        let tag = element.value().name();
        if matches!(
            tag,
            "input" | "form" | "textarea" | "script" | "iframe" | "object" | "embed" | "template"
        ) {
            return false;
        }
        if tag == "meta" {
            let content = element.attr("content").unwrap_or_default();
            if storage_ban(content)
                || element.attr("name").is_some_and(sensitive_name)
                || element
                    .attr("http-equiv")
                    .is_some_and(|v| !v.eq_ignore_ascii_case("content-type"))
            {
                return false;
            }
        }
        for (name, value) in element.value().attrs() {
            if name.starts_with("on")
                || name.starts_with("data-")
                || matches!(
                    name,
                    "nonce" | "srcset" | "srcdoc" | "value" | "action" | "ping" | "formaction"
                )
                || sensitive_name(name)
                || sensitive(value)
                || (matches!(name, "href" | "src")
                    && base
                        .join(value)
                        .ok()
                        .and_then(|url| public_url(url.as_str()).ok())
                        .is_none())
            {
                return false;
            }
        }
    }
    true
}

/// Reapply the current storage and access checks before every analysis, even
/// when a previous binary admitted the response.
pub(super) fn check(records: &[Record], bodies: &[String], created: i64) -> Result<i64> {
    if records.len() != bodies.len()
        || !(1..=RECORDS).contains(&records.len())
        || bodies.iter().map(String::len).sum::<usize>() > TOTAL_BYTES
    {
        return Err(REJECTED);
    }
    let mut targets = HashSet::new();
    let mut deadline = i64::MAX;
    for (record, body) in records.iter().zip(bodies) {
        let target = public_url(&record.url)?;
        if !targets.insert(target)
            || body.len() > BODY_BYTES
            || body.trim().is_empty()
            || body.contains('\0')
            || record.body_digest != crawl::body_digest(body.as_bytes())
            || utc(&record.fetched_at)?.timestamp_millis() > created
        {
            return Err(REJECTED);
        }
        if let Source::Distribution { url, sha256 } = &record.source {
            public_url(url)?;
            if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(REJECTED);
            }
        }
        deadline = deadline.min(utc(&record.retain_until)?.timestamp_millis());
    }
    if deadline <= created || deadline - created > MAX_TTL_MS {
        return Err(REJECTED);
    }
    Ok(deadline)
}

pub(super) fn parse(record: &Record, body: &str) -> Result<Html> {
    let page = content::parse_html(body).map_err(|_| REJECTED)?;
    let url = public_url(&record.url)?;
    // Inspect decoded HTML and adjacent text nodes as well as the original
    // bytes, so entities and inline formatting cannot split a marker.
    if sensitive(body)
        || sensitive(&page.root_element().text().collect::<String>())
        || !markup_allowed(&page, &url)
        || AccessIssue::in_document(&url, &page).is_some()
    {
        return Err(REJECTED);
    }
    Ok(page)
}

pub(super) fn admit(input: &[u8]) -> Result<(Vec<Record>, Vec<String>)> {
    let rows: Vec<Input> = serde_json::from_slice(input).map_err(|_| REJECTED)?;
    if !(1..=RECORDS).contains(&rows.len()) {
        return Err(REJECTED);
    }
    let mut records = Vec::new();
    let mut bodies = Vec::new();
    for row in rows {
        let (source, media_type) = match row.origin {
            Origin::Http {
                status: 200,
                robots_allowed: true,
                headers,
            } => (Source::Http, media(headers)?),
            Origin::Http { .. } => return Err(REJECTED),
            Origin::Distribution {
                url,
                sha256,
                media_type,
            } => (Source::Distribution { url, sha256 }, media_type),
        };
        records.push(Record {
            rights: row.rights,
            retain_until: utc(&row.retain_until)?
                .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
            url: row.url,
            fetched_at: utc(&row.fetched_at)?.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
            media_type,
            source,
            body_digest: crawl::body_digest(row.body.as_bytes()),
        });
        bodies.push(row.body);
    }
    Ok((records, bodies))
}
