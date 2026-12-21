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
    match answer(&topic, excerpt) {
        None => Assessment::Undetermined,
        Some(actual) if actual == expected => Assessment::Support,
        Some(_) => Assessment::Refute,
    }
}

pub(crate) fn conflicts(claim: &str, left: &str, right: &str) -> bool {
    let Some(topic) = query(claim) else {
        return false;
    };
    answer(&topic, left)
        .zip(answer(&topic, right))
        .is_some_and(|(a, b)| a != b)
}

fn query(claim: &str) -> Option<Topic<'_>> {
    static QUESTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^(?i:does) ({SUBJECT}) support ({FEATURE})$"))
            .expect("support question")
    });
    static TOPIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^({SUBJECT}) ({FEATURE}) support$")).expect("support topic")
    });
    let text = claim.strip_suffix(['?', '？']).unwrap_or(claim);
    if let Some((topic, _)) = statement(text.strip_suffix('か').unwrap_or(text)) {
        return Some(topic);
    }
    let (_, [subject, feature]) = QUESTION
        .captures(text)
        .or_else(|| TOPIC.captures(text))?
        .extract();
    capability(subject, feature)
}

fn answer(topic: &Topic<'_>, excerpt: &str) -> Option<bool> {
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
            if answer.is_some_and(|previous| previous != value) {
                return None;
            }
            answer = Some(value);
        }
    }
    answer
}

#[derive(PartialEq, Eq)]
enum Topic<'a> {
    Capability { subject: &'a str, feature: &'a str },
}

const SUBJECT: &str =
    r"[A-Za-z\p{Han}\p{Katakana}][A-Za-z0-9\p{Han}\p{Katakana}ー-]*(?: v[0-9]+(?:\.[0-9]+)*)?";
const FEATURE: &str = r"[A-Za-z\p{Han}\p{Katakana}][A-Za-z0-9\p{Han}\p{Katakana}ー/-]*";

fn named(text: &str) -> bool {
    !matches!(
        text.to_ascii_lowercase().as_str(),
        "it" | "this"
            | "that"
            | "he"
            | "she"
            | "someone"
            | "something"
            | "anyone"
            | "anything"
            | "everyone"
            | "everything"
            | "nobody"
            | "nothing"
            | "none"
            | "who"
            | "what"
            | "which"
    )
}

fn capability<'a>(subject: &'a str, feature: &'a str) -> Option<Topic<'a>> {
    (named(subject) && named(feature)).then_some(Topic::Capability { subject, feature })
}

fn statement(text: &str) -> Option<(Topic<'_>, bool)> {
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
    if let Some(caps) = EN.captures(text) {
        let (_, [subject, verb, feature]) = caps.extract();
        return Some((capability(subject, feature)?, verb == "supports"));
    }
    let (_, [subject, feature, verb, ending]) = JA.captures(text)?.extract();
    let supports = match (verb.contains('非'), ending) {
        (true, "" | "です" | "だ") => false,
        (false, "する" | "します" | "している" | "しています") => true,
        (false, "しない" | "しません" | "していない" | "していません") => false,
        _ => return None,
    };
    Some((capability(subject, feature)?, supports))
}

#[cfg(test)]
mod tests {
    use super::Assessment::*;
    use super::*;

    const YES: &str = "Atlas v2 supports Unicode.";
    const NO: &str = "Atlas v2 does not support Unicode.";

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
