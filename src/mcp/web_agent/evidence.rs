// SPDX-License-Identifier: AGPL-3.0-or-later
use super::{Snapshot, mentions};
use crate::mcp::browser::facts::Kind;
use rmcp::schemars::{self, JsonSchema};
use serde::Serialize;

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub(super) struct Evidence {
    pub id: usize,
    pub kind: Kind,
    pub text: String,
}

#[derive(Debug, PartialEq)]
pub(super) struct Field {
    kind: Kind,
    first: bool,
}

impl Field {
    pub fn parse(goal: &str) -> Option<Self> {
        let goal = goal.to_lowercase();
        let has = |terms: &[&str]| terms.iter().any(|term| mentions(&goal, term));
        let first = has(&["first", "1st", "最初", "先頭", "一番目", "1番目", "一つ目"]);
        let product = has(&["book", "product", "item", "商品", "書籍", "書名", "本の"]);
        let price = has(&["price", "cost", "価格", "値段", "料金"]);
        let title = has(&["title", "タイトル", "題名"]);
        let name = has(&["name", "商品名", "書籍名", "書名"]);
        let date = has(&[
            "publication date",
            "published",
            "公開日",
            "投稿日",
            "発行日",
        ]);
        let row = has(&["row", "行目", "行の", "最初の行", "先頭行"]);
        let heading = has(&["heading", "h1", "見出し"]);
        let mut requested = [
            (
                Kind::Product,
                product && (name || title || (first && !price && !date)),
            ),
            (Kind::Title, title && !product && !heading),
            (Kind::Heading, heading),
            (Kind::Date, date),
            (Kind::Price, price),
            (Kind::Row, row),
        ]
        .into_iter()
        .filter_map(|(kind, yes)| yes.then_some(kind));
        let kind = requested.next()?;
        if requested.next().is_some()
            || has(&[
                "second",
                "last",
                "cheapest",
                "summary",
                "summarize",
                "compare",
                "translate",
                "最後",
                "最安",
                "要約",
                "比較",
                "翻訳",
                "2番目",
                "二番目",
            ])
        {
            return None;
        }
        Some(Self { kind, first })
    }

    // A non-positional request for one of several prices or products is ambiguous.
    pub fn direct<'a>(&self, evidence: &'a [Evidence]) -> Option<&'a Evidence> {
        let mut matching = evidence.iter().filter(|item| item.kind == self.kind);
        let item = matching.next()?;
        (self.first || matching.next().is_none()).then_some(item)
    }

    pub fn accepts(&self, item: &Evidence, evidence: &[Evidence]) -> bool {
        self.kind == item.kind
            && (!self.first || self.direct(evidence).is_some_and(|e| e.id == item.id))
    }
}

pub(super) fn collect(page: &Snapshot, generation: usize) -> Vec<Evidence> {
    let mut items = Vec::new();
    let mut push = |kind, text: &str| {
        let text = text.trim();
        if !text.is_empty() && text.chars().count() <= 400 {
            items.push(Evidence {
                id: generation * 1000 + items.len() + 1,
                kind,
                text: text.to_owned(),
            });
        }
    };
    push(Kind::Title, &page.title);
    for fact in &page.facts {
        push(fact.kind, &fact.text);
    }
    // Text-only pages can lack p elements. Keep quotes verbatim and omit link destinations.
    if !page.facts.iter().any(|f| f.kind == Kind::Passage) {
        for line in page.markdown.lines().filter(|l| !l.contains("](")).take(24) {
            push(Kind::Passage, line);
        }
    }
    items
}

// For an implicit page name, require a short title corroborated by the
// subject of the question. A conflicting primary heading makes it ambiguous.
pub(super) fn page_name<'a>(items: &'a [Evidence], goal: &str) -> Option<&'a Evidence> {
    let goal = goal.to_lowercase();
    if ![
        "its name",
        "site name",
        "page name",
        "サイト名",
        "ページ名",
        "その名称",
    ]
    .iter()
    .any(|word| mentions(&goal, word))
    {
        return None;
    }
    let title = items.iter().find(|e| e.kind == Kind::Title)?;
    if title.text.chars().count() > 80
        || title.text.contains(['|', '–', '—'])
        || items
            .iter()
            .any(|e| e.kind == Kind::Heading && !e.text.eq_ignore_ascii_case(&title.text))
    {
        return None;
    }
    let subject = title.text.to_lowercase();
    subject
        .split(|c: char| !c.is_alphanumeric())
        .any(|term| {
            term.chars().count() >= 4
                && !matches!(term, "name" | "website" | "page" | "site" | "this" | "that")
                && mentions(&goal, term)
        })
        .then_some(title)
}

// Rank whole pieces of evidence. IDs remain tied to the DOM order, even on a retry.
pub(super) fn shortlist(items: &[Evidence], goal: &str, field: Option<&Field>) -> Vec<Evidence> {
    let mut terms = Vec::new();
    for term in goal.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        if term.chars().count() < 2
            || matches!(
                term,
                "the"
                    | "of"
                    | "to"
                    | "as"
                    | "on"
                    | "is"
                    | "its"
                    | "this"
                    | "and"
                    | "an"
                    | "in"
                    | "it"
            )
        {
            continue;
        }
        terms.push(term.to_owned());
        if term.chars().any(crate::mcp::is_cjk_letter) {
            terms.extend(
                term.chars()
                    .zip(term.chars().skip(1))
                    .take(32)
                    .map(|(a, b)| format!("{a}{b}")),
            );
        }
        if terms.len() >= 64 {
            break;
        }
    }
    let mut ranked: Vec<_> = items.iter().collect();
    ranked.sort_by_cached_key(|e| {
        let text = e.text.to_lowercase();
        let score = terms.iter().filter(|term| mentions(&text, term)).count();
        (
            field.is_some_and(|f| f.kind != e.kind),
            e.kind != Kind::Title,
            std::cmp::Reverse(score),
        )
    });
    let mut budget = 2400;
    ranked
        .into_iter()
        .filter(|e| {
            let n = e.text.chars().count();
            if n > budget {
                return false;
            }
            budget -= n;
            true
        })
        .take(12)
        .cloned()
        .collect()
}

impl Evidence {
    pub fn answer(&self, proposed: Option<&str>) -> Option<String> {
        let Some(raw) = proposed else {
            return Some(self.text.clone());
        };
        let normalized = |s: &str| crate::content::normalise(s).to_lowercase();
        let answer = normalized(raw);
        let text = normalized(&self.text);
        if answer == text {
            return Some(self.text.clone());
        }
        // Never accept a changed amount, partial title or reordered identifiers.
        if !matches!(self.kind, Kind::Passage | Kind::Row) || answer.is_empty() {
            return None;
        }
        if answer.chars().any(char::is_numeric) {
            if !text.split_whitespace().any(|word| word == answer) {
                return None;
            }
        } else if !mentions(&text, &answer) {
            return None;
        }
        Some(crate::content::normalise(raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_name_recovery_requires_a_matching_subject_and_no_conflict() {
        let title = Evidence {
            id: 1,
            kind: Kind::Title,
            text: "Snow Museum".into(),
        };
        let goal = "Which museum is described? Give its name.";
        assert!(page_name(std::slice::from_ref(&title), goal).is_some());
        assert!(page_name(std::slice::from_ref(&title), "Give its name").is_none());
        assert!(
            page_name(
                &[
                    title,
                    Evidence {
                        id: 2,
                        kind: Kind::Heading,
                        text: "Opening hours".into()
                    }
                ],
                goal
            )
            .is_none()
        );
    }

    #[test]
    fn field_selection_preserves_order_and_avoids_ambiguous_values() {
        let items = [(1, "£12.90"), (2, "£15.90")].map(|(id, s)| Evidence {
            id,
            kind: Kind::Price,
            text: s.into(),
        });
        let first = Field::parse("先頭商品の価格").unwrap();
        assert_eq!(first.direct(&items).unwrap().text, "£12.90");
        assert!(!first.accepts(&items[1], &items));
        assert!(
            Field::parse("product price")
                .unwrap()
                .direct(&items)
                .is_none()
        );
        assert!(Field::parse("first product name and price").is_none());
        assert!(Field::parse("summarize the page title").is_none());
        assert_eq!(Field::parse("最初の書籍名").unwrap().kind, Kind::Product);
        assert_eq!(Field::parse("publication date").unwrap().kind, Kind::Date);
    }

    #[test]
    fn reject_unrelated_assertions_and_partial_amounts() {
        let item = Evidence {
            id: 1,
            kind: Kind::Row,
            text: "Book  USD 12.95".into(),
        };
        assert!(item.answer(Some("12")).is_none());
        assert!(item.answer(Some("12.99")).is_none());
        assert!(item.answer(Some("Book is free")).is_none());
        assert_eq!(item.answer(Some("12.95")).unwrap(), "12.95");
        assert_eq!(item.answer(None).unwrap(), "Book  USD 12.95");
    }
}
