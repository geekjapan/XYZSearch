// SPDX-License-Identifier: AGPL-3.0-or-later
//! A checkpoint stores fingerprints and counters, never additional page text.
use super::*;
use crate::web::crawl_api::CrawledPage;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StopWhen {
    required_terms: Vec<String>,
    min_gain_percent: u8,
    low_gain_pages: usize,
    min_pages: usize,
}

impl StopWhen {
    pub(super) fn validate(&mut self, limit: usize) -> Result<(), String> {
        for term in &mut self.required_terms {
            *term = normalized(term);
        }
        self.required_terms.sort();
        self.required_terms.dedup();
        if !(1..=50).contains(&self.required_terms.len())
            || self
                .required_terms
                .iter()
                .any(|t| t.is_empty() || t.len() > 256)
            || !(1..=100).contains(&self.min_gain_percent)
            || !(1..=limit).contains(&self.low_gain_pages)
            || !(1..=limit).contains(&self.min_pages)
        {
            return Err("invalid required terms or early stopping limits".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub(super) struct Report {
    pub(super) reason: Option<String>,
    pub(super) remaining: usize,
    pub(super) failures: BTreeMap<String, usize>,
    pub(super) listings: usize,
    pub(super) budget_limited: bool,
    unmet: Vec<String>,
    gain_percent: Vec<u8>,
    low_gain_streak: usize,
}

impl Report {
    pub(super) fn new(goal: Option<&StopWhen>) -> Self {
        Self {
            unmet: goal.map(|g| g.required_terms.clone()).unwrap_or_default(),
            ..Default::default()
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Coverage {
    accepted: Vec<Sample>,
}

#[derive(Serialize, Deserialize)]
struct Sample {
    body: String,
    readable: String,
    scope: String,
    grams: BTreeSet<u64>,
}

pub(super) struct Observation {
    pub(super) key: String,
    fresh: Option<Sample>,
}

fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn edition(page: &CrawledPage) -> String {
    static VERSION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)^(?:v?\d+(?:\.\d+)*|nightly|beta|stable|latest|[a-z]{2}(?:-[a-z]{2})?)$",
        )
        .unwrap()
    });
    let mut parts = vec![page.language.clone().unwrap_or_default()];
    if let Ok(url) = url::Url::parse(&page.url) {
        if let Some(segments) = url.path_segments() {
            parts.extend(segments.filter(|p| VERSION.is_match(p)).map(str::to_owned));
        }
        for (k, v) in url.query_pairs() {
            if matches!(k.as_ref(), "v" | "version" | "edition" | "lang" | "locale") {
                parts.push(v.to_string());
            }
        }
    }
    parts.join("/")
}

/// A deterministic bottom-k sample of character 4-grams works for both spaced
/// and unsegmented scripts. No snippets are retained in the checkpoint.
fn sample(text: &str) -> BTreeSet<u64> {
    const MAX_GRAMS: usize = 128;
    let chars = text.chars().map(|c| c as u64).collect::<Vec<_>>();
    let mut grams = BTreeSet::new();
    for window in chars.windows(chars.len().clamp(1, 4)) {
        let hash = window.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, c| {
            (hash ^ c).wrapping_mul(0x0100_0000_01b3)
        });
        grams.insert(hash);
        if grams.len() > MAX_GRAMS {
            grams.pop_last();
        }
    }
    grams
}

impl Coverage {
    pub(super) fn inspect(&self, page: &CrawledPage, text: &str) -> Option<Observation> {
        if page.status != "ok"
            || page.error_kind.is_some()
            || page.directives().noindex
            || text.trim().is_empty()
        {
            return None;
        }
        let text = normalized(text);
        let edition = edition(page);
        let readable = page
            .fingerprint
            .clone()
            .unwrap_or_else(|| crate::crawl::body_digest(text.as_bytes()));
        let body = crate::crawl::body_digest(format!("{edition}\n{readable}").as_bytes());
        let scope = crate::crawl::body_digest(
            format!(
                "{}\n{}\n{}",
                edition,
                themes::host(&page.url),
                page.title.as_deref().unwrap_or("")
            )
            .as_bytes(),
        );
        let grams = sample(&text);
        for previous in &self.accepted {
            // Require the same host and heading for fuzzy matches. An exact
            // mirror may move hosts, but a translation or edition remains distinct.
            if previous.body == body
                || (scope == previous.scope
                    && page.title.as_ref().is_some_and(|s| !s.trim().is_empty())
                    && grams.len() >= 64
                    && grams.intersection(&previous.grams).count() * 100
                        >= 95 * grams.len().max(previous.grams.len()))
            {
                return Some(Observation {
                    key: previous.body.clone(),
                    fresh: None,
                });
            }
        }
        Some(Observation {
            key: body.clone(),
            fresh: Some(Sample {
                body,
                readable,
                scope,
                grams,
            }),
        })
    }

    /// Called only after the page's durable write succeeded. A duplicate can
    /// neither fulfill a missing term nor advance the saturation counter.
    pub(super) fn accept(
        &mut self,
        item: Observation,
        report: &mut Report,
        goal: Option<&StopWhen>,
        text: &str,
    ) -> bool {
        let Some(sample) = item.fresh else {
            return false;
        };
        if self.accepted.iter().any(|p| p.readable == sample.readable) {
            self.accepted.push(sample);
            return false;
        }
        let mut remaining = sample.grams.clone();
        for prev in &self.accepted {
            remaining.retain(|item| !prev.grams.contains(item));
            if remaining.is_empty() {
                break;
            }
        }
        let gain = (100 * remaining.len() / sample.grams.len()) as u8;
        self.accepted.push(sample);
        report.gain_percent.push(gain);
        let Some(goal) = goal else { return false };
        let text = normalized(text);
        report
            .unmet
            .retain(|term| !crate::query::contains_concept(&text, term));
        if report.unmet.is_empty() && gain < goal.min_gain_percent {
            report.low_gain_streak += 1;
        } else {
            report.low_gain_streak = 0;
        }
        report.gain_percent.len() >= goal.min_pages && report.low_gain_streak >= goal.low_gain_pages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, lang: &str) -> CrawledPage {
        CrawledPage {
            url: url.into(),
            status: "ok",
            language: Some(lang.into()),
            title: Some("Reference".into()),
            ..Default::default()
        }
    }

    fn goal() -> StopWhen {
        StopWhen {
            required_terms: vec!["ownership".into(), "借用".into()],
            min_gain_percent: 40,
            low_gain_pages: 2,
            min_pages: 3,
        }
    }

    fn run(interrupt: bool) -> (usize, Report) {
        let goal = goal();
        let mut report = Report::new(Some(&goal));
        let mut state = Coverage::default();
        let text = "ownership with examples on borrowed data and the rules of modern languages";
        let same = text.to_uppercase();
        let bodies = [
            text,
            &same,
            "借用 with examples on borrowed data and the rules of modern languages",
            "An extension with examples on borrowed data and the rules of modern languages",
            "Unused body which must remain untouched",
        ];
        for (i, body) in bodies.into_iter().enumerate() {
            let page = page(&format!("https://docs.test/en/p{i}"), "en");
            let sample = state.inspect(&page, body).unwrap();
            let stop = state.accept(sample, &mut report, Some(&goal), body);
            if interrupt && i == 2 {
                let data = serde_json::to_string(&(state, report)).unwrap();
                (state, report) = serde_json::from_str(&data).unwrap();
            }
            if stop {
                return (i + 1, report);
            }
        }
        panic!("coverage never saturated")
    }

    #[test]
    fn resume_preserves_progress_and_stop_position() {
        let (n, report) = run(false);
        let (resumed, after) = run(true);
        assert_eq!((n, resumed), (4, 4));
        assert_eq!(report, after);
        assert!(report.unmet.is_empty());
        assert_eq!(report.gain_percent.len(), 3);
    }

    #[test]
    fn excluded_bodies_and_accidental_substrings_do_not_meet_goals() {
        let mut state = Coverage::default();
        let mut page = page("https://docs.test", "en");
        for kind in ["robots", "challenge", "login_required", "denied"] {
            page.error_kind = Some(kind);
            assert!(state.inspect(&page, "ownership 借用").is_none());
        }
        page.error_kind = None;
        page.robots = Some("noindex".into());
        assert!(state.inspect(&page, "ownership 借用").is_none());
        page.robots = None;
        assert!(state.inspect(&page, "").is_none());
        let mut report = Report::new(Some(&goal()));
        for body in ["coownership", "Ownership", "OWNERSHIP"] {
            let sample = state.inspect(&page, body).unwrap();
            assert!(!state.accept(sample, &mut report, Some(&goal()), body));
        }
        assert_eq!(report.unmet, ["借用"]);
        assert_eq!(report.gain_percent.len(), 2);
    }

    #[test]
    fn near_copies_preserve_other_editions_languages_and_themes() {
        let mut state = Coverage::default();
        let body = (0..500).map(|n| format!("item {n} ")).collect::<String>();
        let old = page("https://docs.test/v1/start", "en");
        let first = state.inspect(&old, &body).unwrap();
        let key = first.key.clone();
        assert!(!state.accept(first, &mut Report::default(), None, &body));
        let other = page("https://docs.test/v1/other", "en");
        assert_eq!(
            state.inspect(&other, &(body.clone() + "!")).unwrap().key,
            key
        );
        let revised = page("https://docs.test/v2/start", "en");
        assert_ne!(state.inspect(&revised, &body).unwrap().key, key);
        assert_ne!(
            state.inspect(&page(&old.url, "ja"), &body).unwrap().key,
            key
        );
        assert!(
            Coverage::default()
                .inspect(&old, &body)
                .unwrap()
                .fresh
                .is_some()
        );
    }
}
