// SPDX-License-Identifier: AGPL-3.0-or-later
//! Standalone comparator. Only synthetic public fixtures from compare.py enter here.
use rustscrapling_adaptive::{element_to_dict, relocate_with_report, ElementDict};
use rustscrapling_dom::{
    html5_backend::{parse_html, Html5Options},
    Dom, NodeId,
};
use rustscrapling_select::{css::css, Selection};
use serde_json::{json, Value};
use std::{io, time::Instant};

fn select(doc: &Dom, root: NodeId, expr: &str, model: Option<&ElementDict>) -> Option<NodeId> {
    let hits = css(doc, root, expr).unwrap();
    match hits.as_slice() {
        [Selection::Element(id)] => Some(*id),
        [] => {
            let report = relocate_with_report(doc, root, model?, 40, 3, 0.5);
            match report.selected.as_slice() {
                [single] => Some(single.node_id),
                _ => None,
            }
        }
        _ => None,
    }
}

fn main() {
    let input: Value = serde_json::from_reader(io::stdin().lock()).unwrap();
    let parse = |s: &str| parse_html(s, &Html5Options::default()).unwrap();
    let before = parse(input["before"].as_str().unwrap());
    let row_selector = input["row"].as_str().unwrap();
    let field_selector = input["field"].as_str().unwrap();
    let row = select(&before, before.root, row_selector, None).unwrap();
    let field = select(&before, row, field_selector, None).unwrap();
    let row_model = element_to_dict(&before, row);
    let field_model = element_to_dict(&before, field);
    for html in input["pages"].as_array().unwrap() {
        let run = || {
            let doc = parse(html.as_str().unwrap());
            let row = select(&doc, doc.root, row_selector, Some(&row_model))?;
            let field = select(&doc, row, field_selector, Some(&field_model))?;
            Some(doc.text_content(field))
        };
        let value = run();
        let mut times = vec![];
        for _ in 0..input["samples"].as_u64().unwrap() {
            let start = Instant::now();
            let next = run();
            times.push(start.elapsed().as_nanos() as u64);
            assert_eq!(next, value);
        }
        println!("{}", json!({"value":value,"ns":times}));
    }
}
