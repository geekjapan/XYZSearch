// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

impl Source {
    pub(super) fn official_engine(self) -> Option<&'static str> {
        match self {
            Self::Egov => Some("egov"),
            Self::Worldbank => Some("worldbank"),
            _ => None,
        }
    }

    pub(super) fn accepts_id(self, id: &str) -> bool {
        match self {
            Self::Egov => crate::engines::official::egov::lookup(id).is_some(),
            Self::Worldbank => crate::engines::official::worldbank::valid_id(id),
            _ => false,
        }
    }
}

impl McpServer {
    pub(super) fn document_lookup(&self, source: Source, ids: &[String]) -> Result<Plan, String> {
        let [id] = ids else {
            return Err("supply one official record ID".into());
        };
        if !source.accepts_id(id) {
            return Err("invalid official record ID".into());
        }
        let args: SearchArgs = serde_json::from_value(json!({"query":id,"mode":"external"}))
            .map_err(|e| e.to_string())?;
        let (request, _) = self.build_request(args)?;
        Ok(Plan::Document(Box::new(request)))
    }
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Record {
    source: Source,
    id: String,
    version: String,
    title: String,
    url: String,
    excerpt: String,
    metadata: BTreeMap<String, String>,
    #[serde(flatten)]
    measurement: Option<Measurement>,
}

#[derive(Serialize, JsonSchema)]
struct Measurement {
    value: Option<serde_json::Number>,
}

impl Record {
    pub(super) fn mention(&self, claim: &str) -> Option<String> {
        (self.source == Source::Egov
            && self.metadata.contains_key("article")
            && self.excerpt.to_lowercase().contains(claim))
        .then(|| self.url.clone())
    }
}

pub(super) fn collect(
    source: Source,
    items: Vec<Item>,
    stats: &mut Comparison,
    out: &mut Vec<Record>,
) {
    let before = out.len();
    for Item { mut hit, .. } in items {
        let (Some(id), Some(version)) = (hit.metadata.remove("id"), hit.metadata.remove("version"))
        else {
            stats.warning = Some(Reason::InvalidResponse);
            continue;
        };
        let measurement = (source == Source::Worldbank).then(|| Measurement {
            value: hit
                .metadata
                .remove("value")
                .and_then(|raw| raw.parse().ok()),
        });
        out.push(Record {
            measurement,
            source,
            id,
            version,
            title: hit.title,
            url: hit.url,
            excerpt: hit.content,
            metadata: hit.metadata,
        });
    }
    let count = out.len() - before;
    stats.records = Some(count);
    stats.status = match (count, stats.warning.is_some()) {
        (0, true) => Status::Error,
        (0, false) => Status::Empty,
        (_, true) => Status::Partial,
        (_, false) => Status::Ok,
    }
}
