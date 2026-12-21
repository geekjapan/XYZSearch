// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use serde::Deserialize;

pub(super) const ORIGIN: &str = "https://laws.e-gov.go.jp";
const LIMIT: usize = 10;

pub(crate) fn lookup(text: &str) -> Option<(&str, &str)> {
    let (id, article) = text.split_once('#').unwrap_or((text, "1"));
    ((valid_id(id) || law_id(id).is_some())
        && (1..=4).contains(&article.len())
        && !article.starts_with('0')
        && article.bytes().all(|c| c.is_ascii_digit()))
    .then_some((id, article))
}

pub(super) fn path(text: &str) -> Result<String, EngineError> {
    if let Some((id, article)) = lookup(text) {
        return Ok(format!("/api/2/law_data/{id}?elm=Article_{article}"));
    }
    if text.is_empty() || text.chars().count() > 120 || text.contains(['#', '/', '?']) {
        return Err(EngineError::Message(
            "supply a law title of 1–120 characters".into(),
        ));
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("law_title", text)
        .append_pair("limit", &LIMIT.to_string())
        .finish();
    Ok(format!("/api/2/laws?{query}"))
}

#[derive(Deserialize)]
struct Laws {
    laws: Vec<Law>,
}

#[derive(Deserialize)]
struct Law {
    law_info: LawInfo,
    revision_info: Revision,
    law_full_text: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct LawInfo {
    law_id: String,
    law_num: String,
    promulgation_date: String,
}

#[derive(Deserialize)]
struct Revision {
    law_title: String,
    law_revision_id: String,
    updated: String,
    amendment_enforcement_date: Option<String>,
    current_revision_status: String,
    repeal_status: String,
    repeal_date: Option<String>,
    remain_in_force: Option<bool>,
}

fn valid_id(id: &str) -> bool {
    id.len() == 15
        && id.bytes().take(3).all(|c| c.is_ascii_digit())
        && id
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn law_id(revision: &str) -> Option<&str> {
    let mut parts = revision.split('_');
    let id = parts.next()?;
    let date = parts.next()?;
    let amendment = parts.next()?;
    (parts.next().is_none()
        && valid_id(id)
        && date.len() == 8
        && date.bytes().all(|c| c.is_ascii_digit())
        && valid_id(amendment))
    .then_some(id)
}

impl Law {
    fn hit(self, requested: Option<(&str, &str)>) -> Result<SearchResult, EngineError> {
        let info = self.law_info;
        let revision = self.revision_info;
        if law_id(&revision.law_revision_id) != Some(info.law_id.as_str()) {
            return Err(invalid());
        }
        let mut article = "1";
        if let Some((id, number)) = requested {
            if info.law_id != id && revision.law_revision_id != id {
                return Err(invalid());
            }
            article = number;
        }
        let url = format!(
            "{ORIGIN}/api/2/law_data/{}?elm=Article_{article}",
            revision.law_revision_id
        );
        let mut hit = SearchResult::new(url, revision.law_title)
            .with_content(format!(
                "e-Gov 法令検索 · {} · {} · {}",
                info.law_num, revision.current_revision_status, revision.repeal_status
            ))
            .with_metadata("id", info.law_id)
            .with_metadata("version", revision.law_revision_id)
            .with_metadata("updated", revision.updated)
            .with_metadata("law_number", info.law_num)
            .with_metadata("promulgated_on", info.promulgation_date)
            .with_metadata("revision_status", revision.current_revision_status)
            .with_metadata("repeal_status", revision.repeal_status);
        if let Some(date) = revision.amendment_enforcement_date {
            hit = hit.with_metadata("effective_on", date);
        }
        if let Some(processed) = revision.repeal_date {
            hit = hit.with_metadata("repeal_processed_on", processed);
        }
        if let Some(remain) = revision.remain_in_force {
            hit = hit.with_metadata("remain_in_force", remain.to_string());
        }
        if requested.is_some() {
            let node = self.law_full_text.ok_or_else(invalid)?;
            if node["tag"] != "Article" || node["attr"]["Num"] != article {
                return Err(invalid());
            }
            let mut text = String::new();
            append_text(&node, &mut text);
            if text.trim().is_empty() {
                return Err(invalid());
            }
            hit.content = text.trim().chars().take(500).collect();
            hit = hit.with_metadata("article", article).with_metadata(
                "excerpt_truncated",
                (text.trim().chars().count() > 500).to_string(),
            );
        }
        Ok(hit)
    }
}

fn append_text(node: &serde_json::Value, text: &mut String) {
    if let Some(piece) = node.as_str() {
        text.push_str(piece);
    } else if let Some(children) = node["children"].as_array() {
        if node["tag"] == "Paragraph" {
            text.push('\n');
        }
        for part in children {
            append_text(part, text);
        }
    }
}

pub(super) fn parse(
    response: &EngineResponse,
    query: &str,
) -> Result<Vec<EngineItem>, EngineError> {
    if let Some(requested) = lookup(query) {
        let law: Law = serde_json::from_slice(&response.body).map_err(|_| invalid())?;
        return Ok(vec![EngineItem::Result(law.hit(Some(requested))?)]);
    }
    let page: Laws = serde_json::from_slice(&response.body).map_err(|_| invalid())?;
    page.laws
        .into_iter()
        .take(LIMIT)
        .map(|law| law.hit(None).map(EngineItem::Result))
        .collect()
}
