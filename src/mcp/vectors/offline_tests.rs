// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::localindex::Page;

const A: &str = "https://manual.example/alpha";
const B: &str = "https://manual.example/beta";
const C: &str = "https://manual.example/other";

fn scope() -> Scope {
    Scope::parse(
        serde_json::to_string(&json!({
            "theme":"docs", "urls":[A,B], "agents":["allowed"]
        }))
        .unwrap()
        .as_bytes(),
    )
    .unwrap()
}

#[test]
fn scope_requires_both_the_right_agent_and_the_right_theme() {
    let scope = scope();
    assert!(scope.authorize("allowed", Some("docs")).is_ok());
    assert!(scope.authorize("", None).is_ok());
    assert!(scope.authorize("allowed", Some("other")).is_err());
    assert!(scope.authorize("other", None).is_err());
    assert!(Scope::parse(br#"{"theme":"docs","agents":[],"urls":[]}"#).is_err());
    let oversize = json!({"theme":"docs","agents":[],"urls":["u".repeat(8193)]});
    assert!(Scope::parse(&serde_json::to_vec(&oversize).unwrap()).is_err());
    assert!(Scope::parse(br#"{"theme":"", "agents":[], "urls":[]}"#).is_err());
    assert!(Scope::parse(br#"{"theme":"docs","agents":[],"urls":["a"],"extra":1}"#).is_err());
}

fn indexed() -> (tempfile::TempDir, LocalIndex, Vec<VectorHit>) {
    let tmp = tempfile::tempdir().unwrap();
    let db = LocalIndex::open_for_write(tmp.path()).unwrap();
    for (url, title) in [(A, "guide"), (B, "advice"), (C, "guide")] {
        db.add(&Page {
            url,
            title,
            body: "text",
            lang: "en",
            snippet: "",
        })
        .unwrap();
    }
    db.commit().unwrap();
    let mut stream = Vec::new();
    db.export_vector_inputs(&mut stream).unwrap();
    let mut ranked: Vec<_> = stream
        .split(|b| *b == b'\n')
        .filter(|s| !s.is_empty())
        .map(|line| {
            let mut v: serde_json::Value = serde_json::from_slice(line).unwrap();
            v.as_object_mut().unwrap().remove("input");
            v["similarity"] = json!(0.99);
            serde_json::from_value(v).unwrap()
        })
        .collect();
    ranked.sort_by(|a: &VectorHit, b| b.url.cmp(&a.url));
    (tmp, db, ranked)
}

#[test]
fn fusion_rechecks_live_documents_and_filters_both_lists_on_failure() {
    let (_tmp, db, ranked) = indexed();
    let lexical = vec![A.to_owned(), C.to_owned()];
    let combined = fuse(&db, &scope(), &lexical, Ok(ranked.clone()), "e5", 5).unwrap();
    assert_eq!(
        combined
            .results
            .iter()
            .map(|h| h.document.url.as_str())
            .collect::<Vec<_>>(),
        [A, B]
    );
    let fallback = fuse(&db, &scope(), &lexical, Err("deadline exceeded"), "e5", 5).unwrap();
    assert!(fallback.warning.unwrap().contains("deadline"));
    assert_eq!(fallback.results.len(), 1);
    assert_eq!(fallback.results[0].document.url, A);
    db.delete_url(B).unwrap();
    db.upsert_page(&Page {
        url: A,
        title: "changed",
        body: "text",
        lang: "en",
        snippet: "",
    })
    .unwrap();
    let after = fuse(&db, &scope(), &[], Ok(ranked), "e5", 5).unwrap();
    assert!(after.results.is_empty());
    assert!(after.warning.unwrap().contains("stale"));
}

#[test]
fn weak_dense_neighbors_do_not_turn_empty_results_into_matches() {
    let (_tmp, db, mut ranked) = indexed();
    for hit in &mut ranked {
        hit.similarity = 0.1;
    }
    let answer = fuse(&db, &scope(), &[], Ok(ranked), "e5", 5).unwrap();
    assert!(answer.results.is_empty());
}
