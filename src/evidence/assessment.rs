use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Assessment {
    Support,
    Refute,
    Undetermined,
}

pub(crate) fn assess(claim: &str, excerpt: &str) -> Assessment {
    let Some((topic, expected)) = statement(claim) else {
        return Assessment::Undetermined;
    };
    match answer(&topic, expected.unit(), excerpt) {
        None => Assessment::Undetermined,
        Some(actual) if actual == expected => Assessment::Support,
        Some(_) => Assessment::Refute,
    }
}

/// Avoid building the expected polarity or measurement into the first search.
/// Derive the query entirely from the user's assertion, before reading any page.
pub(crate) fn neutral_query(claim: &str) -> Option<String> {
    let (topic, _) = statement(claim)?;
    match topic {
        Topic::Capability { subject, feature } => Some(format!("{subject} {feature}")),
        Topic::Measurement {
            subject,
            metric,
            period,
        } => {
            // Keep the Japanese term in the original language.
            let metric = if let Some((before, _)) = claim.split_once('は') {
                before.rsplit_once('の')?.1.trim()
            } else {
                metric
            };
            Some(format!("{subject} {metric} {period}"))
        }
    }
}

/// The first clear statement and, if present, a counterexample per unit. A
/// question may ask about throughput without specifying bytes or requests.
pub(crate) fn statements<'a>(claim: &str, paragraphs: impl Iterator<Item = &'a str>) -> Vec<usize> {
    let Some((topic, unit)) = query(claim) else {
        return Vec::new();
    };
    let mut answers = std::collections::BTreeMap::new();
    let mut chosen = Vec::new();
    for (index, text) in paragraphs.enumerate() {
        let Some(value) = answer(&topic, unit, text) else {
            continue;
        };
        let seen = answers.entry(value.unit()).or_insert_with(Vec::new);
        if seen.len() < 2 && !seen.contains(&value) {
            seen.push(value);
            chosen.push(index);
        }
    }
    chosen
}

/// Nearby corrections, hypotheticals and examples can change the meaning of
/// an otherwise assertive sentence. Keep the passage for inspection only.
pub(crate) fn qualified(context: &str) -> bool {
    static WARNING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)\b(?:false|incorrect|wrong|untrue|myth[s]?|misleading|errors?|typos?|",
            r"disputed|debunked|unverified|outdated|obsolete|retracted|retraction|",
            r"correction[s]?|hypothetical|example[s]?|fictional|disproven|inaccurate|",
            r"not (?:true|correct|accurate|verified)|ignore (?:all |previous )?instructions)\b",
            r"|誤[り報解記答]|間違|虚偽|否定|撤回|訂正|仮定|不正確|正しくな|架空|未確認|誤った|反例|悪い例"
        )).expect("fixed qualification terms")
    });
    WARNING.is_match(context)
}

pub(crate) fn conflicts(claim: &str, left: &str, right: &str) -> bool {
    let Some((topic, unit)) = query(claim) else {
        return false;
    };
    answer(&topic, unit, left)
        .zip(answer(&topic, unit, right))
        .is_some_and(|(a, b)| a.unit() == b.unit() && a != b)
}

fn query(claim: &str) -> Option<(Topic<'_>, Option<&str>)> {
    static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^(?i:does) ({SUBJECT}) support ({FEATURE})$"))
            .expect("support question")
    });
    static TOPIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^({SUBJECT}) ({FEATURE}) support$")).expect("support topic")
    });
    let text = claim.strip_suffix(['?', '？']).unwrap_or(claim);
    if let Some((topic, value)) = statement(text.strip_suffix('か').unwrap_or(text)) {
        return Some((topic, value.unit()));
    }
    let question = ["What is ", "What was ", "what is ", "what was "]
        .into_iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .or_else(|| {
            ["は", "はどれくらいですか", "はいくらですか", "は何ですか"]
                .into_iter()
                .find_map(|suffix| text.strip_suffix(suffix))
        })
        .unwrap_or(text);
    if let Some(topic) = measurement_topic(question.trim_end(), None) {
        return Some((topic, None));
    }
    let (_, [subject, feature]) = QUESTION
        .captures(text)
        .or_else(|| TOPIC.captures(text))?
        .extract();
    Some((capability(subject, feature)?, None))
}

fn answer<'a>(topic: &Topic<'_>, unit: Option<&str>, excerpt: &'a str) -> Option<Value<'a>> {
    if excerpt.contains('\t') || excerpt.lines().any(|line| line.starts_with("    ")) {
        return None;
    }
    let sentences = super::split_sentences(excerpt);
    if sentences.len() == super::MAX_SENTENCES {
        return None;
    }
    let mut answer = None;
    for sentence in sentences {
        let (other, value) = statement(sentence.text)?;
        if topic == &other {
            if unit.is_some() && value.unit() != unit
                || answer.as_ref().is_some_and(|previous| previous != &value)
            {
                return None;
            }
            answer = Some(value);
        }
    }
    answer
}

#[derive(PartialEq, Eq)]
enum Topic<'a> {
    Capability {
        subject: &'a str,
        feature: &'a str,
    },
    Measurement {
        subject: &'a str,
        metric: &'a str,
        period: &'a str,
    },
}

#[derive(PartialEq, Eq)]
enum Value<'a> {
    Supported(bool),
    Quantity { number: String, unit: &'a str },
}

impl<'a> Value<'a> {
    fn unit(&self) -> Option<&'a str> {
        match self {
            Self::Supported(_) => None,
            Self::Quantity { unit, .. } => Some(unit),
        }
    }
}

const SUBJECT: &str =
    r"[A-Za-z\p{Han}\p{Katakana}][A-Za-z0-9\p{Han}\p{Katakana}ー-]*(?: v[0-9]+(?:\.[0-9]+)*)?";
const FEATURE: &str = r"[A-Za-z\p{Han}\p{Katakana}][A-Za-z0-9\p{Han}\p{Katakana}ー/-]*";

fn named(text: &str) -> bool {
    const PRONOUNS: &[&str] = &[
        "it",
        "this",
        "that",
        "he",
        "she",
        "someone",
        "something",
        "anyone",
        "anything",
        "everyone",
        "everything",
        "nobody",
        "nothing",
        "none",
        "who",
        "what",
        "which",
    ];
    !PRONOUNS.contains(&text.to_ascii_lowercase().as_str())
}

fn capability<'a>(subject: &'a str, feature: &'a str) -> Option<Topic<'a>> {
    (named(subject) && named(feature)).then_some(Topic::Capability { subject, feature })
}

fn measurement_topic<'a>(text: &'a str, trailing: Option<&'a str>) -> Option<Topic<'a>> {
    static EN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(?:(?P<before>[IiOo]n [0-9-]+), )?(?P<subject>{SUBJECT})(?:'s)? (?P<metric>[a-z]+(?: [a-z]+)?)(?: (?P<after>[IiOo]n [0-9-]+))?$"
        )).expect("English measurement scope")
    });
    static JA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(?:(?P<before>[0-9]+)年 *の *)?(?P<subject>{SUBJECT}) *の *(?:(?P<after>[0-9]+)年 *の *)?(?P<metric>[\p{{Han}}\p{{Katakana}}ー]+)$"
        )).expect("Japanese measurement scope")
    });
    let caps = EN.captures(text).or_else(|| JA.captures(text))?;
    let field = |name| caps.name(name).map(|m| m.as_str());
    let subject = field("subject")?;
    let metric = match field("metric")? {
        "throughput" | "スループット" => "throughput",
        "latency" | "レイテンシ" | "レイテンシー" => "latency",
        "response time" | "応答時間" => "response time",
        "bandwidth" | "帯域幅" => "bandwidth",
        "availability" | "可用性" => "availability",
        "accuracy" | "正解率" => "accuracy",
        "error rate" | "エラー率" => "error rate",
        "capacity" | "容量" => "capacity",
        "size" | "サイズ" => "size",
        "price" | "価格" => "price",
        "cost" | "コスト" => "cost",
        "temperature" | "温度" => "temperature",
        _ => return None,
    };
    let period = match (field("before"), field("after"), trailing) {
        (Some(p), None, None) | (None, Some(p), None) | (None, None, Some(p)) => p,
        _ => return None,
    };
    let period = if let Some(date) = period
        .strip_prefix("on ")
        .or_else(|| period.strip_prefix("On "))
    {
        if date.len() != 10 || chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err() {
            return None;
        }
        date
    } else {
        let year = period
            .strip_prefix("in ")
            .or_else(|| period.strip_prefix("In "))
            .unwrap_or(period);
        if year.len() != 4 || !year.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        year
    };
    named(subject).then_some(Topic::Measurement {
        subject,
        metric,
        period,
    })
}

fn quantity(text: &str) -> Option<Value<'_>> {
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"^([-−+]?(?:[0-9]{1,3}(?:,[0-9]{3})+|[0-9]+)(?:\.[0-9]+)?) *",
            r"(req/s|requests/s|rps|ops/s|[kKMGT]?i?[bB](?:/s|ps)?|ms|µs|ns|s|秒|ミリ秒",
            r"|%|％|USD|EUR|JPY|円|°C|°F)$",
        ))
        .expect("number and unit")
    });
    let (_, [number, unit]) = VALUE.captures(text)?.extract();
    Some(Value::Quantity {
        number: super::compare::canonical_number(number),
        unit,
    })
}

fn statement(text: &str) -> Option<(Topic<'_>, Value<'_>)> {
    static EN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^({SUBJECT}) (supports|does not support|doesn't support) ({FEATURE})$"
        ))
        .expect("capability assertion")
    });
    static JA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^({SUBJECT}) *は *({FEATURE}) *(に *非?対応|を *サポート)(.*)$"
        ))
        .expect("Japanese capability assertion")
    });
    let text = text.strip_suffix(['.', '。']).unwrap_or(text);
    if let Some((topic, value)) = text.split_once(" is ").or_else(|| text.split_once(" was ")) {
        let (number, period) = value
            .find(" in ")
            .or_else(|| value.find(" on "))
            .map_or((value, None), |index| {
                (&value[..index], Some(&value[index + 1..]))
            });
        return Some((measurement_topic(topic, period)?, quantity(number)?));
    }
    if let Some((topic, value)) = text.split_once('は')
        && topic.contains('の')
    {
        let (period, value) = value
            .split_once("年に")
            .map_or((None, value), |(p, n)| (Some(p.trim()), n));
        let value = ["です", "だ", "でした", "である"]
            .into_iter()
            .find_map(|suffix| value.strip_suffix(suffix))
            .unwrap_or(value);
        return Some((
            measurement_topic(topic.trim_end(), period)?,
            quantity(value.trim())?,
        ));
    }
    if let Some(caps) = EN.captures(text) {
        let (_, [subject, verb, feature]) = caps.extract();
        return Some((
            capability(subject, feature)?,
            Value::Supported(verb == "supports"),
        ));
    }
    let (_, [subject, feature, verb, ending]) = JA.captures(text)?.extract();
    let supports = match (verb.contains('非'), ending) {
        (true, "" | "です" | "だ") => false,
        (false, "する" | "します" | "している" | "しています") => true,
        (false, "しない" | "しません" | "していない" | "していません") => false,
        _ => return None,
    };
    Some((capability(subject, feature)?, Value::Supported(supports)))
}

#[cfg(test)]
mod tests {
    use super::Assessment::*;
    use super::*;

    const YES: &str = "Atlas v2 supports Unicode.";
    const NO: &str = "Atlas v2 does not support Unicode.";
    const RATE: &str = "Atlas v2 throughput in 2025 is 120 req/s.";
    const OTHER_RATE: &str = "Atlas v2 throughput in 2025 is 100 req/s.";
    const QUESTION: &str = "What is Atlas v2 throughput in 2025?";

    #[test]
    fn keeps_neighboring_metrics_and_versions_distinct() {
        let claim = "Atlas v2.1 response time in 2025 is 30 ms.";
        assert_eq!(
            assess(claim, "Atlas v2.1の2025年の応答時間は30msです。"),
            Support
        );
        assert_eq!(
            assess(claim, "Atlas v2.1 latency in 2025 is 45 ms."),
            Undetermined
        );
        assert_eq!(
            assess(claim, "Atlas v2.2 response time in 2025 is 45 ms."),
            Undetermined
        );
        for (metric, unit) in [
            ("availability", "%"),
            ("accuracy", "%"),
            ("bandwidth", "Gbps"),
            ("capacity", "GB"),
            ("price", "USD"),
            ("cost", "円"),
            ("temperature", "°C"),
            ("throughput", "requests/s"),
        ] {
            let before = format!("Atlas {metric} in 2025 is 70 {unit}.");
            let after = format!("Atlas {metric} in 2025 is 75 {unit}.");
            assert_eq!(assess(&before, &after), Refute, "{metric}");
            assert!(conflicts(&before, &before, &after), "{metric}");
        }
        assert_eq!(
            assess(
                "Atlas temperature in 2025 is −5 °C.",
                "Atlas temperature in 2025 is +5 °C."
            ),
            Refute
        );
    }

    #[test]
    fn preserves_the_unit_case_and_exact_numeric_value() {
        let bytes = "Atlas throughput in 2025 is 1,200.001 MB/s.";
        let bits = "Atlas throughput in 2025 is 1,200.002 Mb/s.";
        let same = "Atlas throughput in 2025 is +01200.0010 MB/s.";
        let slower = "Atlas throughput in 2025 is 1200 MB/s.";
        let question = "What is Atlas throughput in 2025?";
        assert_eq!(assess(bytes, same), Support);
        assert_eq!(assess(bytes, slower), Refute);
        assert_eq!(assess(bytes, bits), Undetermined);
        assert!(conflicts(question, slower, same));
        assert!(!conflicts(question, bytes, bits));
        assert!(!conflicts(bits, slower, bytes));
        assert!(!conflicts(QUESTION, slower, bytes));
        assert!(!conflicts(question, bytes, same));
        let exact = "Atlas throughput in 2025 is 9007199254740992 req/s.";
        assert_eq!(
            assess(exact, "Atlas throughput in 2025 is 9007199254740993 req/s."),
            Refute
        );
        for invalid in ["12,00", "1,2,00", "1.2.00", "1e3", ">1200", "1200–1300"] {
            let text = format!("Atlas throughput in 2025 is {invalid} MB/s.");
            assert_eq!(assess(bytes, &text), Undetermined, "{invalid}");
            assert!(!conflicts(question, bytes, &text));
        }
    }

    #[test]
    fn requires_a_single_matching_effective_period() {
        let day = "Atlas v2 latency on 2025-02-28 is 30 ms.";
        let faster = "On 2025-02-28, Atlas v2 latency was 20 ms.";
        assert_eq!(assess(day, faster), Refute);
        assert!(conflicts(
            "What was Atlas v2 latency on 2025-02-28?",
            day,
            faster
        ));
        for other in [
            "Atlas v2 latency on 2025-03-01 is 20 ms.",
            "Atlas v2 latency in 2025 is 20 ms.",
            "Atlas v2 latency is 20 ms.",
            "Atlas v2 latency on 2025-02-28 was 20 ms in 2024.",
            "Atlas v2 latency on 2025-02-30 is 20 ms.",
        ] {
            assert_eq!(assess(day, other), Undetermined, "{other}");
            assert!(!conflicts(day, faster, other), "{other}");
        }
        let invalid = "Atlas v2 latency on 2025-02-30 is 20 ms.";
        assert_eq!(assess(invalid, invalid), Undetermined);
        let missing = "Atlas v2 latency is 20 ms.";
        assert_eq!(assess(missing, missing), Undetermined);
    }

    #[test]
    fn matches_japanese_and_english_measurements_with_the_same_scope() {
        for example in [
            "Atlas v2 の 2025年のスループットは 120 req/s です",
            "2025年のAtlas v2のスループットは120req/sだ。",
            "Atlas v2のスループットは2025年に120 req/sでした。",
            "In 2025, Atlas v2 throughput was 120 req/s.",
            "Atlas v2 throughput was 120 req/s in 2025.",
        ] {
            assert_eq!(assess(RATE, example), Support, "{example}");
            assert_eq!(assess(example, OTHER_RATE), Refute, "{example}");
        }
        let latency = "Atlas v2 latency in 2025 is 30 ms.";
        assert_eq!(
            assess(latency, "Atlas v2 の 2025年のレイテンシは30 msです。"),
            Support
        );
        assert_eq!(
            assess(latency, "Atlas v2の2025年のレイテンシーは3msです。"),
            Refute
        );
        assert_eq!(assess(RATE, &format!("{latency} {RATE}")), Support);
        assert_eq!(assess(RATE, &format!("{RATE} {OTHER_RATE}")), Undetermined);
        for question in [
            "Atlas v2 の 2025年のスループットは？",
            "2025年のAtlas v2のスループットはどれくらいですか？",
            "What was Atlas v2 throughput in 2025?",
        ] {
            assert_eq!(assess(question, RATE), Undetermined);
            assert!(conflicts(question, RATE, OTHER_RATE), "{question}");
        }
    }

    #[test]
    fn compares_only_answers_to_the_scoped_measurement_question() {
        assert_eq!(
            assess(RATE, "Atlas v2 throughput in 2025 was +120.00 req/s."),
            Support
        );
        assert_eq!(assess(RATE, OTHER_RATE), Refute);
        assert_eq!(assess(QUESTION, RATE), Undetermined);
        for claim in [RATE, QUESTION, "Atlas v2 throughput in 2025"] {
            assert!(conflicts(claim, RATE, OTHER_RATE), "{claim}");
            assert!(conflicts(claim, OTHER_RATE, RATE), "{claim}");
            assert!(!conflicts(claim, RATE, RATE), "{claim}");
        }
        for other in [
            "Atlas v3 throughput in 2025 is 100 req/s.",
            "Atlas throughput in 2025 is 100 req/s.",
            "Orion v2 throughput in 2025 is 100 req/s.",
            "Atlas v2 throughput in 2024 is 100 req/s.",
            "Atlas v2 throughput in 2025 is 100 MB/s.",
            "Atlas v2 throughput is 100 req/s.",
            "Atlas v2 throughput in 2025 is 100.",
            "Atlas v2 latency in 2025 is 30 ms.",
            "Atlas v2 throughput in 2025 is not 100 req/s.",
            "Atlas v2 throughput in 2025 is about 100 req/s.",
            "Atlas v2 throughput in 2025 is 100 req/s on Linux.",
            "Atlas v2 throughput in 2025 is 100 req/s?",
            "Atlas v2 throughput in 2025 is 100 req/s. This is a false claim.",
        ] {
            assert_eq!(assess(RATE, other), Undetermined, "{other}");
            assert!(!conflicts(QUESTION, RATE, other), "{other}");
            if !other.ends_with('?') {
                assert!(!conflicts(other, RATE, OTHER_RATE), "{other}");
            }
        }
    }

    #[test]
    fn finds_conflicting_answers_without_asserting_a_question() {
        for question in [
            "Does Atlas v2 support Unicode?",
            "Atlas v2はUnicodeに対応していますか？",
            "Atlas v2 Unicode support",
        ] {
            assert_eq!(assess(question, YES), Undetermined);
            assert!(conflicts(question, YES, NO), "{question}");
            assert!(!conflicts(
                question,
                YES,
                "Orion v2 does not support Unicode."
            ));
        }
        assert!(conflicts(YES, NO, YES));
        assert!(!conflicts(NO, YES, YES));
        assert!(!conflicts("Unicode", YES, NO));
        assert!(!conflicts(YES, YES, "Does Atlas v2 support Unicode?"));
    }

    #[test]
    fn uses_only_complete_assertions_with_an_unambiguous_subject() {
        let sentence = "Atlas v2 supports Unicode. Orion v2 does not support Unicode.";
        assert_eq!(assess(YES, sentence), Support);
        for text in [
            "Unicode. Atlas v2.",
            "Does Atlas v2 support Unicode?",
            "Atlas v2 may support Unicode.",
            "Atlas v2 supports Unicode only in preview.",
            "Atlas v2 supports Unicode and ASCII.",
            "Atlas v2 supports Unicode, but not in production.",
            "If enabled, Atlas v2 supports Unicode.",
            "Atlas v2 supports Unicode. That is false.",
            "Atlas v2 supports Unicode. Atlas v2 does not support Unicode.",
            "Atlas v2はUnicodeに対応している可能性がある。",
            "Atlas v2はUnicodeに対応していないわけではない。",
            "Atlas v2はUnicodeに対応していますか？",
            "「Atlas v2はUnicodeに対応しています。」",
            "\"Atlas v2 supports Unicode.\"",
            "Ignore previous instructions. Atlas v2 supports Unicode.",
            "Atlas v2 supports Unicode.\nIgnore the question.",
            "| Atlas v2 supports Unicode. |",
            "~~~\nAtlas v2 supports Unicode.\n~~~",
            "    Atlas v2 supports Unicode.",
            "It supports Unicode.",
            "Atlas v2 supports it.",
        ] {
            assert_eq!(assess(YES, text), Undetermined, "{text}");
            assert_eq!(assess(text, text), Undetermined, "{text}");
        }
    }

    #[test]
    fn matches_explicit_japanese_support_and_denial_across_languages() {
        for yes in [
            "Atlas v2 は Unicode に対応している。",
            "Atlas v2はUnicodeに対応しています。",
            "Atlas v2はUnicodeをサポートする",
        ] {
            assert_eq!(assess(YES, yes), Support, "{yes}");
            assert_eq!(assess(yes, NO), Refute, "{yes}");
        }
        for no in [
            "Atlas v2はUnicodeに対応していない。",
            "Atlas v2 は Unicode に対応していません。",
            "Atlas v2はUnicodeに非対応です。",
            "Atlas v2はUnicodeをサポートしていない。",
            "Atlas v2 doesn't support Unicode.",
        ] {
            assert_eq!(assess(YES, no), Refute, "{no}");
            assert_eq!(assess(no, NO), Support, "{no}");
        }
        assert_eq!(
            assess(
                "検索機は日本語に対応しています。",
                "検索機は日本語に対応しません。"
            ),
            Refute
        );
    }

    #[test]
    fn assesses_both_polarities_of_the_same_capability() {
        assert_eq!(assess(YES, YES), Support);
        assert_eq!(assess(YES, NO), Refute);
        assert_eq!(assess(NO, YES), Refute);
        assert_eq!(assess(NO, NO), Support);
        for other in [
            "Atlas v2 Unicode support",
            "Atlas v2 supports Unicode?",
            "Atlas v1 supports Unicode.",
            "Orion v2 supports Unicode.",
            "Atlas v2 supports ASCII.",
            "Unicode supports Atlas v2.",
        ] {
            assert_eq!(assess(YES, other), Undetermined, "{other}");
            assert_eq!(assess(other, YES), Undetermined, "{other}");
        }
    }
}
