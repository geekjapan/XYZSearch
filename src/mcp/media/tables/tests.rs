// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::content::Selection;

const SOURCE: &str = "https://example.org/statistics";

fn query(options: Value) -> Result<TableRequest, String> {
    let mut input = options;
    input["url"] = json!(SOURCE);
    let request: TableRequest = serde_json::from_value(input).map_err(|e| e.to_string())?;
    request.validate()?;
    Ok(request)
}

fn read(body: &str, options: Value) -> Result<Items, String> {
    let request = query(options)?;
    let page = Selection::html();
    request
        .extract(&page.parse(body)?.html, SOURCE.into())
        .map(|json| json.0)
}

#[test]
fn bounded_pages_and_ranges_are_explicit() {
    for args in [
        json!({"format":"cells","limit":51}),
        json!({"offset":1000}),
        json!({"index":0}),
        json!({"format":"series","index":32}),
        json!({"format":"rows","url2":"https://example.com/"}),
        json!({"format":"other"}),
    ] {
        assert!(query(args).is_err());
    }
    let sample = include_str!("../statistics.html");
    for format in ["cells", "series"] {
        let items = read(sample, json!({"format":format,"index":31})).unwrap();
        assert!(items.data.is_empty() && !items.truncated);
        let items = read(sample, json!({"format":format,"offset":9})).unwrap();
        assert!(items.data.is_empty() && !items.truncated);
    }
    for invalid in [
        "<table><tr><td rowspan=1001>1",
        "<table><tr><td colspan=33>2",
        "<table><tr><td>A<td rowspan=2>B<tr><td colspan=2>3",
        &"<table></table>".repeat(33),
        &format!("<table><tr><th>{}", "n".repeat(LABEL_BYTES + 1)),
        &format!("<table><tr><td>{}", "a".repeat(FIELD_BYTES + 1)),
    ] {
        assert!(read(invalid, json!({"format":"cells"})).is_err());
    }
    assert!(
        read(
            &"<svg role=img></svg>".repeat(33),
            json!({"format":"series"})
        )
        .is_err()
    );
    let points = format!(
        "<svg role='img' data-series='s'>{}</svg>",
        "<rect data-label='x' data-value='7'/>".repeat(1001)
    );
    let rows = format!("<table>{}</table>", "<tr><td>7</td></tr>".repeat(1001));
    for (format, body) in [("series", points), ("cells", rows)] {
        let last = read(&body, json!({"format":format,"offset":999})).unwrap();
        assert_eq!(last.data.len(), 1);
        assert!(last.truncated && last.next_offset.is_none());
    }
}

#[test]
fn hidden_nested_and_rowgroup_data_keep_their_boundaries() {
    let html = r#"
        <table hidden><tr><td>bad</td></tr></table>
        <table><thead><tr><th>City<th>Population (people)</thead>
        <tbody><tr><th scope=rowgroup rowspan=0>NY<td>15<span hidden>bad</span>
        <tr><td>16<table><tr><td>42</td></tr></table></td></tr>
        </tbody><tbody><tr><td>LA<td>13</tbody></table>"#;
    let items = read(html, json!({"format":"cells","index":0})).unwrap();
    assert_eq!(items.data.len(), 4);
    assert_eq!(items.data[1]["cells"][0]["rowspan"], 2);
    assert_eq!(items.data[1]["cells"][1]["raw"], "15");
    assert_eq!(items.data[2]["cells"][0]["raw"], "16");
    assert_eq!(items.data[2]["row_headers"], json!(["NY"]));
    assert_eq!(items.data[3]["row_headers"], json!([]));
    assert_eq!(items.data[3]["cells"][1]["unit"], "people");
    assert_eq!(
        read(html, json!({"format":"cells","index":1}))
            .unwrap()
            .data[0]["cells"][0]["raw"],
        "42"
    );
    assert!(
        !serde_json::to_string(&read(html, json!({})).unwrap())
            .unwrap()
            .contains("bad")
    );
}

#[test]
fn transposed_metrics_use_visible_row_headers_without_changing_the_column_path() {
    let html = r#"<table>
        <tr><th scope=row>商品コード<td>123
        <tr><th scope=row>売上 (円)<td>1,234
        <tr><th scope=row>日付<td>2025-02-28
        <tr><th scope=row>2025<td>42
        <tr><th scope=row>Tokyo<span hidden> ID</span><td>17
        <tr><th hidden scope=row>Product ID<td>23
        <tr><td>商品コード<td>34
        <tr><td>56<th scope=row>Product ID
    </table>"#;
    let items = read(html, json!({"format":"cells","limit":8})).unwrap();
    for (row, col, kind, value, unit) in [
        (0_usize, 1_usize, "text", Value::Null, None),
        (1, 1, "number", json!(1234.0), Some("円")),
        (2, 1, "date", json!("2025-02-28"), None),
        (3, 1, "number", json!(42.0), None),
        (4, 1, "number", json!(17.0), None),
        (5, 0, "number", json!(23.0), None),
        (6, 1, "number", json!(34.0), None),
        (7, 0, "text", Value::Null, None),
    ] {
        let cell = &items.data[row]["cells"][col];
        assert_eq!(cell["kind"], kind, "{cell}");
        assert_eq!(cell["value"], value, "{cell}");
        assert_eq!(cell["unit"], json!(unit), "{cell}");
        assert_eq!(cell["headers"], json!([]), "{cell}");
    }
    assert_eq!(items.data[0]["cells"][1]["raw"], "123");
    assert_eq!(items.data[1]["cells"][1]["raw"], "1,234");
    assert_eq!(items.data[3]["cells"][0]["kind"], "text");
    assert_eq!(items.data[4]["row_headers"], json!(["Tokyo"]));
    assert_eq!(items.data[5]["row_headers"], json!([]));
    assert_eq!(
        read(html, json!({})).unwrap().data[1],
        json!(["売上 (円)", "1,234"])
    );
}

#[test]
fn row_units_do_not_resolve_ambiguous_or_explicitly_associated_cells() {
    let html = r#"<table>
        <tr><th scope=row>売上 (円)<td>7%<td colspan=2>10<td headers="other">15<td>8<sup>2</sup>
        <tr><th scope=col id="other">ID<td>30
        <tr><th scope=row>Tokyo<span hidden> (kg)</span><td>30
    </table>"#;
    let items = read(html, json!({"format":"cells"})).unwrap();
    for cell in &items.data[0]["cells"].as_array().unwrap()[1..] {
        assert_eq!(cell["kind"], "text", "{cell}");
        assert!(cell["unit"].is_null() && cell["value"].is_null(), "{cell}");
    }
    for row in &items.data[1..] {
        assert_eq!(row["cells"][1]["value"], 30.0);
        assert!(row["cells"][1]["unit"].is_null());
    }
}

#[test]
fn active_rowspans_constrain_inference_after_offset_and_expire_at_section_end() {
    let html = r#"<table><thead><tr><th>Metric<th>Value<th>Mass (kg)</thead>
        <tbody><tr><th scope=rowgroup rowspan=0>Product ID<td>101<td>1
        <tr><td>102<td>2</tbody>
        <tbody><tr><th scope=row rowspan=2>売上 (円)<td>10<td>1
        <tr><td>1,234<td>12
        <tr><th scope=row>Tokyo<td>10<td>3</tbody></table>"#;
    let items = read(html, json!({"format":"cells","offset":2})).unwrap();
    assert_eq!(items.data[0]["row_headers"], json!(["Product ID"]));
    assert_eq!(items.data[0]["cells"][0]["kind"], "text");
    assert_eq!(items.data[0]["cells"][1]["kind"], "text");
    assert_eq!(items.data[2]["row_headers"], json!(["売上 (円)"]));
    let sales = &items.data[2]["cells"][0];
    assert_eq!(sales["headers"], json!(["Value"]));
    assert_eq!(sales["unit"], "円");
    assert_eq!(sales["value"], 1234.0);
    let conflict = &items.data[2]["cells"][1];
    assert_eq!(conflict["headers"], json!(["Mass (kg)"]));
    assert_eq!(conflict["kind"], "text");
    assert!(conflict["value"].is_null() && conflict["unit"].is_null());
    assert_eq!(items.data[3]["cells"][1]["value"], 10.0);
    assert_eq!(items.data[3]["cells"][2]["unit"], "kg");
}

#[test]
fn reject_inferred_untrusted_and_aggregate_values() {
    let html = r#"
    <svg role="img" data-series="one">
    <circle cx="50" cy="70"/><rect data-label="stale" data-value="1,2"/>
    <rect hidden data-label="hid" data-value="10"/>
    <rect data-label="missing" data-value="NaN"/>
    </svg>
    <script>plot([1,2,3])</script>
    <script type="application/vnd.vegalite.v5+json" src="https://example.org/chart"></script>
    <script type="application/vnd.vegalite.v5+json">{"mark":"bar",
    "data":{"values":[{"x":"a","y":8}]},"encoding":{"x":{"field":"x"},
    "y":{"field":"y","type":"quantitative","aggregate":"sum"}}}</script>"#;
    let items = read(html, json!({"format":"series"})).unwrap();
    assert_eq!(items.data.len(), 1);
    assert!(items.data[0]["value"].is_null());
}

// Deliberately mirrors the previous reader, including the parser it used.
fn legacy(body: &str, args: &Rows) -> Items {
    let doc = Html::parse_document(body);
    let rows = Selector::parse("table tr").unwrap();
    args.page(
        SOURCE.into(),
        doc.select(&rows).map(|row| {
            let cells: Vec<_> = row
                .child_elements()
                .filter(|el| matches!(el.value().name(), "th" | "td"))
                .map(|el| normalise(&el.text().collect::<String>()))
                .collect();
            json!(cells)
        }),
    )
    .unwrap()
    .0
}

fn large() -> String {
    let mut table = String::from(
        "<table><caption>年次統計</caption><tr><th>Name<th>ID<th>件数<th>Change<th>金額（円）<th>Date</tr>",
    );
    for n in 1..=999 {
        table.push_str(&format!("<tr><th scope='row'>都市 {n}</th><td>{n:05}</td><td>{n}</td><td>3.4%</td><td>12,000</td><td>2025-03-01</td></tr>"));
    }
    table.push_str("</table>");
    table
}

#[test]
fn default_pages_match_legacy_for_all_1000_rows() {
    let body = large();
    for offset in (0..1000).step_by(50) {
        let req = query(json!({"limit":50,"offset":offset})).unwrap();
        let expected = legacy(&body, &req.rows());
        let actual = req
            .extract(&Selection::html().parse(&body).unwrap().html, SOURCE.into())
            .unwrap()
            .0;
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
    }
}

#[test]
#[ignore = "opt-in release measurement, one format per process"]
fn measure_statistics() {
    use std::time::Instant;
    let mode = std::env::var("STATISTICS_FORMAT").unwrap();
    assert!(matches!(mode.as_str(), "legacy" | "rows" | "cells"));
    let body = large();
    let mut times = Vec::new();
    for run in 0..26 {
        let now = Instant::now();
        let args = json!({"limit":10,"offset":990});
        let data = if mode == "legacy" {
            legacy(&body, &query(args).unwrap().rows())
        } else {
            read(&body, json!({"limit":10,"offset":990,"format":mode})).unwrap()
        };
        let bytes = serde_json::to_vec(&data).unwrap();
        let elapsed = now.elapsed().as_micros();
        assert_eq!(data.data.len(), 10);
        assert!(bytes.len() <= 24_000);
        if mode == "cells" {
            assert_eq!(data.data[9]["cells"][4]["value"], 12000.0);
        } else {
            assert_eq!(data.data[9][4], "12,000");
        }
        if run > 0 {
            times.push(elapsed);
        }
    }
    times.sort_unstable();
    println!(
        "format={mode} bytes={} median_us={} p95_us={}",
        body.len(),
        times[12],
        times[23]
    );
}

#[test]
fn footnotes_and_separate_lines_never_become_an_invented_number() {
    let html = "<table><tr><th>People<th>Weight<th>List<tr><td>18<sup>2</sup><td>5<br>7<td><p>3</p><p>4</p></table>";
    let items = read(html, json!({"format":"cells"})).unwrap();
    for cell in items.data[1]["cells"].as_array().unwrap() {
        assert!(cell["value"].is_null(), "{cell}");
    }
}
