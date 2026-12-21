// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::evidence::{
    SourceDocument,
    assessment::{self, Assessment},
    content_terms, evaluate_independence,
};
use std::fmt::Write;

#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(deny_unknown_fields)]
pub(super) struct Location {
    pub source: usize,
    pub block: usize,
}

#[derive(Clone, Serialize, JsonSchema)]
pub(super) struct Observation {
    #[serde(flatten)]
    pub location: Location,
    #[schemars(with = "String")]
    pub assessment: Assessment,
    pub exact_mention: bool,
}

#[derive(Clone, Serialize, JsonSchema)]
pub(super) struct Finding {
    pub item: usize,
    pub question: String,
    #[schemars(with = "String")]
    pub assessment: Assessment,
    pub independent_support: usize,
    pub independent_refute: usize,
    pub evidence: Vec<Observation>,
    pub conflicts: Vec<[Location; 2]>,
}

impl Finding {
    pub fn open(&self) -> bool {
        self.assessment == Assessment::Undetermined
    }
}

pub(super) fn analyze(
    questions: &[String],
    docs: &[SourceDocument],
    sources: &mut [Value],
) -> Vec<Finding> {
    let independence = evaluate_independence(docs);
    for cluster in independence.clusters {
        for id in &cluster.member_source_ids {
            let source = &mut sources[id.parse::<usize>().expect("assigned source number") - 1];
            source["cluster"] = json!(cluster.cluster_id + 1);
            if cluster.member_source_ids.len() > 1 {
                source["cluster_reason"] = json!(cluster.reason);
            }
        }
    }
    questions
        .iter()
        .enumerate()
        .map(|(i, claim)| finding(i + 1, claim, sources))
        .collect()
}

fn finding(item: usize, claim: &str, sources: &[Value]) -> Finding {
    let mut support = BTreeSet::new();
    let mut refute = BTreeSet::new();
    let mut passages: Vec<(Location, &str)> = Vec::new();
    let mut evidence = Vec::new();
    let mut conflicts = Vec::new();
    let terms = content_terms(claim);
    let literal = claim.to_lowercase();
    for (n, source) in sources.iter().enumerate() {
        let Some(blocks) = source["blocks"].as_array() else {
            continue;
        };
        let Some(cluster) = source["cluster"].as_u64() else {
            continue;
        };
        for (b, block) in blocks.iter().enumerate() {
            let Some(text) = block["excerpt"]["text"].as_str() else {
                continue;
            };
            let location = Location {
                source: n + 1,
                block: b + 1,
            };
            let context_only = block["context_only"] == true;
            let assessment = if context_only {
                Assessment::Undetermined
            } else {
                assessment::assess(claim, text)
            };
            let exact_mention = recent::exact_mention(text, &literal);
            match assessment {
                Assessment::Support => {
                    support.insert(cluster);
                }
                Assessment::Refute => {
                    refute.insert(cluster);
                }
                Assessment::Undetermined
                    if !exact_mention && content_terms(text).is_disjoint(&terms) =>
                {
                    continue;
                }
                _ => {}
            }
            if !context_only {
                for (previous, other) in &passages {
                    if assessment::conflicts(claim, other, text) {
                        conflicts.push([*previous, location]);
                    }
                }
                passages.push((location, text));
            }
            evidence.push(Observation {
                location,
                assessment,
                exact_mention,
            });
        }
    }
    let assessment = match (support.len(), refute.len(), conflicts.is_empty()) {
        (2.., 0, true) => Assessment::Support,
        (0, 2.., true) => Assessment::Refute,
        _ => Assessment::Undetermined,
    };
    Finding {
        item,
        question: claim.to_owned(),
        assessment,
        independent_support: support.len(),
        independent_refute: refute.len(),
        evidence,
        conflicts,
    }
}

pub(super) fn label(status: Assessment) -> &'static str {
    match status {
        Assessment::Support => "support",
        Assessment::Refute => "refute",
        Assessment::Undetermined => "undetermined",
    }
}

pub(super) fn escaped(text: &str) -> String {
    let mut result = String::new();
    for c in text.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            result.push(' ');
        } else if c.is_ascii_punctuation() {
            write!(result, "&#{};", c as u8).unwrap();
        } else {
            result.push(c);
        }
    }
    result
}

fn pointer(loc: Location) -> String {
    format!("[{}·{}][s{}]", loc.source, loc.block, loc.source)
}

pub(super) fn markdown(items: &[Finding], sources: &[Value]) -> String {
    let mut text = String::from(
        "| Question | Assessment | Independent + / − | Source · block | Conflicts |\n|---|---|---|---|---|\n",
    );
    for item in items {
        let links = item
            .evidence
            .iter()
            .map(|e| format!("{} {}", pointer(e.location), label(e.assessment)))
            .collect::<Vec<_>>();
        let pairs = item
            .conflicts
            .iter()
            .map(|[a, b]| format!("{} ↔ {}", pointer(*a), pointer(*b)))
            .collect::<Vec<_>>();
        writeln!(
            text,
            "| {} | {} | {} / {} | {} | {} |",
            escaped(&item.question),
            label(item.assessment),
            item.independent_support,
            item.independent_refute,
            links.join(", "),
            pairs.join(", ")
        )
        .unwrap();
    }
    if !sources.is_empty() {
        text.push_str("\n## Sources\n\n");
    }
    for (n, s) in sources.iter().enumerate() {
        let id = n + 1;
        let target = s["source_url"]
            .as_str()
            .or_else(|| s["url"].as_str())
            .unwrap_or("");
        let state = s["status"].as_str().unwrap_or("unknown");
        let reason = if s["primary_candidate"] == true {
            " · primary candidate"
        } else {
            ""
        };
        let cluster = s["cluster"]
            .as_u64()
            .map_or_else(|| "?".into(), |v| v.to_string());
        let modified = s["modified_at"].as_str().unwrap_or("unknown");
        let version = s["document_sha256"]
            .as_str()
            .and_then(|s| s.get(..12))
            .unwrap_or("unknown");
        writeln!(text,"- [{id}][s{id}] {state}{reason} · group {cluster} · updated {modified} · version {version}").unwrap();
        for (i, block) in s["blocks"].as_array().into_iter().flatten().enumerate() {
            if let Some(quote) = block["excerpt"]["text"].as_str() {
                writeln!(text, "  - {id}·{} “{}”", i + 1, escaped(quote)).unwrap();
            }
        }
        if let Some(url) = crate::content::source_url(target) {
            writeln!(text, "\n[s{id}]: <{url}>\n").unwrap();
        }
    }
    text
}
