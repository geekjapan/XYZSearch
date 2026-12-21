// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::settings::EngineConfig;

const LAW: &str = "405AC0000000088";
const REVISION: &str = "405AC0000000088_20260724_508AC0000000066";
const ARTICLE: &str = "https://laws.e-gov.go.jp/api/2/law_data/405AC0000000088_20260724_508AC0000000066?elm=Article_1";

fn law() -> Value {
    json!({
        "law_info":{"law_id":LAW,"law_num":"平成五年法律第八十八号","promulgation_date":"1993-11-12"},
        "revision_info":{"law_title":"行政手続法","law_revision_id":REVISION,
            "amendment_enforcement_date":"2026-07-24","updated":"2026-07-24T13:10:39+09:00",
            "current_revision_status":"CurrentEnforced","repeal_status":"None"}
    })
}

async fn engines(
    selected: &[&str],
    handler: impl Fn(Uri, HeaderMap) -> Response + Send + Sync + 'static,
) -> (Client, Arc<AtomicUsize>) {
    let (mut server, requests) = fixture(handler).await;
    let mut settings = (*server.searcher.settings).clone();
    settings.engines = selected
        .iter()
        .map(|name| {
            let category = if *name == "yacy" { "general" } else { name };
            let mut config = EngineConfig::new(name, name, name, &[category]);
            config.base_url = server.providers.origin.clone();
            config
        })
        .collect();
    settings.outgoing.retries = 0;
    settings.outgoing.host_spacing_overrides.clear();
    server.searcher = Arc::new(Searcher::new(settings).unwrap());
    server.direct = false;
    (connect(server).await, requests)
}

#[tokio::test]
async fn explicit_egov_title_search_preserves_the_public_revision_and_its_citation() {
    let (client, requests) = engines(&["egov"], |uri, _| {
        assert_eq!(uri.path(), "/api/2/laws");
        let params = query(&uri);
        assert_eq!(params["law_title"], "行政手続法");
        assert_eq!(params["limit"], "10");
        axum::Json(json!({"total_count":1,"count":1,"laws":[law()]})).into_response()
    })
    .await;
    let out = call(
        &client,
        "search",
        json!({
            "mode":"external","categories":["egov"],"query":"行政手続法"
        }),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(out["results"].as_array().unwrap().len(), 1);
    let hit = &out["results"][0];
    assert_eq!(hit["title"], "行政手続法");
    assert_eq!(hit["url"], ARTICLE);
    let metadata = hit["metadata"].as_str().unwrap();
    for expected in [LAW, REVISION, "2026-07-24", "CurrentEnforced"] {
        assert!(metadata.contains(expected), "{expected}");
    }
}

fn article() -> Value {
    let mut data = law();
    data["law_full_text"] = json!({"tag":"Article","attr":{"Num":"1"},"children":[
        {"tag":"ArticleTitle","attr":{},"children":["第一条"]},
        {"tag":"Paragraph","attr":{"Num":"1"},"children":[
            {"tag":"ParagraphSentence","children":[{"tag":"Sentence","children":["行政運営における公正の確保"]}]}
        ]}
    ]});
    data
}

#[tokio::test]
async fn the_requested_law_revision_supplies_the_cited_article_outside_a_rolling_window() {
    let (client, requests) = engines(&["egov"], |uri, _| {
        assert_eq!(uri.path(), format!("/api/2/law_data/{REVISION}"));
        assert_eq!(query(&uri)["elm"], "Article_1");
        axum::Json(article()).into_response()
    })
    .await;
    let report = call(
        &client,
        "research_sources",
        json!({
            "lookup":[REVISION],"mode":"external","sources":["egov"],"days":1
        }),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let stats = &report["comparison"]["egov"];
    assert_eq!(stats["operation"], "lookup");
    assert_eq!(stats["status"], "ok");
    assert_eq!(stats["records"], 1);
    assert!(stats["effective_start"].is_null());
    assert_eq!(report["timeline"], json!([]));
    let record = &report["official_records"][0];
    assert_eq!(record["source"], "egov");
    assert_eq!(record["id"], LAW);
    assert_eq!(record["version"], REVISION);
    assert_eq!(record["url"], ARTICLE);
    assert_eq!(record["metadata"]["article"], "1");
    assert!(
        record["excerpt"]
            .as_str()
            .unwrap()
            .contains("行政運営における公正の確保")
    );
}

#[tokio::test]
async fn an_unrequested_law_revision_or_article_is_never_cited() {
    let (client, requests) = engines(&["egov"], |_, _| {
        let mut data = article();
        data["revision_info"]["law_revision_id"] =
            json!("405AC0000000088_20140101_000000000000000");
        axum::Json(data).into_response()
    })
    .await;
    let report = call(
        &client,
        "research_sources",
        json!({
            "lookup":[REVISION],"mode":"external","sources":["egov"]
        }),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert!(report.get("official_records").is_none());
    assert_eq!(report["comparison"]["egov"]["status"], "error");
}

const OBSERVATION: &str = "JPN:SP.POP.TOTL:2023";
const INDICATOR_URL: &str =
    "https://api.worldbank.org/v2/country/JPN/indicator/SP.POP.TOTL?date=2023&source=2&format=json";

fn observation(value: Value) -> Value {
    json!([{"page":1,"pages":1,"per_page":50,"total":1,"sourceid":"2","lastupdated":"2026-12-16"},
        [{"indicator":{"id":"SP.POP.TOTL","value":"Population, total"},
        "country":{"id":"JP","value":"Japan"},"countryiso3code":"JPN","date":"2023",
        "value":value,"unit":"","obs_status":"","decimal":0}]
    ])
}

#[tokio::test]
async fn the_same_observation_can_be_found_in_english_and_retrieved_by_id() {
    let (client, requests) = engines(&["worldbank"], |uri, headers| {
        assert_eq!(uri.path(), "/v2/country/JPN/indicator/SP.POP.TOTL");
        let params = query(&uri);
        assert_eq!(params["date"], "2023");
        assert_eq!(params["source"], "2");
        assert_eq!(params["format"], "json");
        assert!(!headers.contains_key("authorization"));
        axum::Json(observation(json!(124516650))).into_response()
    })
    .await;
    let found = call(
        &client,
        "search",
        json!({"mode":"external","query":"Japan population 2023","categories":["worldbank"]}),
    )
    .await;
    let hit = &found["results"][0];
    assert_eq!(hit["url"], INDICATOR_URL);
    assert!(hit["metadata"].as_str().unwrap().contains(OBSERVATION));
    assert!(hit["snippet"].as_str().unwrap().contains("124516650"));
    let out = call(
        &client,
        "research_sources",
        json!({"mode":"external","sources":["worldbank"],"lookup":[OBSERVATION]}),
    )
    .await;
    let record = &out["official_records"][0];
    assert_eq!(record["id"], OBSERVATION);
    assert_eq!(record["version"], "2026-12-16");
    assert_eq!(record["metadata"]["year"], "2023");
    assert_eq!(record["metadata"]["unit"], "people");
    assert_eq!(record["value"], 124516650);
    assert_eq!(record["url"], INDICATOR_URL);
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn missing_statistics_never_become_zero_and_mismatched_years_are_not_cited() {
    for value in [json!(0), json!(null), json!("wrong-year")] {
        let returned = value.clone();
        let (client, calls) = engines(&["worldbank"], move |_, _| {
            let mut data = observation(returned.clone());
            if returned == "wrong-year" {
                data[1][0]["date"] = json!("2021");
                data[1][0]["value"] = json!(100);
            }
            axum::Json(data).into_response()
        })
        .await;
        let out = call(
            &client,
            "research_sources",
            json!({"mode":"external","sources":["worldbank"],"query":"日本 人口 2023"}),
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        if value == "wrong-year" {
            assert!(out.get("official_records").is_none());
            assert_eq!(out["comparison"]["worldbank"]["status"], "error");
        } else {
            let record = &out["official_records"][0];
            assert_eq!(record.get("value"), Some(&value));
            assert_eq!(
                record["metadata"]["value_status"],
                if value.is_null() {
                    "missing"
                } else {
                    "reported"
                }
            );
        }
    }
}

#[tokio::test]
async fn public_records_are_disabled_by_default_and_an_unselected_engine_receives_nothing() {
    let plain = connect(server("research")).await;
    let caps = call(&plain, "get_capabilities", json!({})).await;
    assert_eq!(caps["discovery"]["official_sources"], json!([]));
    let disabled = call(
        &plain,
        "research_sources",
        json!({
            "mode":"external","sources":["egov"],"query":"行政手続法"
        }),
    )
    .await;
    assert_eq!(disabled["comparison"]["egov"]["requests"], 0);
    assert_eq!(disabled["comparison"]["egov"]["warning"], "not_configured");
    let defaults = Settings::defaults();
    for id in ["egov", "worldbank"] {
        assert_eq!(defaults.engine(id).unwrap().disabled, Some(true));
        assert!(!defaults.enabled_engines().any(|e| e.engine == id));
    }
    let (client, requests) = engines(&["egov", "worldbank", "yacy"], |uri, _| {
        assert_eq!(uri.path(), "/yacysearch.json");
        axum::Json(
            json!({"channels":[{"items":[{"title":"Sample","link":"https://example.org/"}]}]}),
        )
        .into_response()
    })
    .await;
    let _ = call(
        &client,
        "search",
        json!({"query":"Japan population 2023","mode":"external"}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let _ = call(
        &client,
        "research_sources",
        json!({"query":"行政手続法","mode":"external"}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    for params in [
        json!({"query":"行政手続法","mode":"local","sources":["egov"]}),
        json!({"lookup":["not a law"],"mode":"external","sources":["egov"]}),
        json!({"lookup":[REVISION,LAW],"mode":"external","sources":["egov"]}),
        json!({"lookup":[OBSERVATION],"mode":"external","sources":["egov"]}),
        json!({"lookup":["JPN:UNKNOWN:2023"],"mode":"external","sources":["worldbank"]}),
        json!({"lookup":["JPN:SP.POP.TOTL:2023?foo"],"mode":"external","sources":["worldbank"]}),
    ] {
        let result = client
            .call_tool(tool("research_sources", params))
            .await
            .unwrap();
        assert!(result.is_error.unwrap_or(false));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_repealed_revision_is_labeled_and_only_the_requested_article_is_cited() {
    let (client, requests) = engines(&["egov"], |uri, _| {
        assert_eq!(query(&uri)["elm"], "Article_2");
        let mut data = article();
        data["law_full_text"]["attr"]["Num"] = json!("2");
        data["law_full_text"]["children"][0]["children"][0] = json!("第二条");
        data["revision_info"]["repeal_status"] = json!("Repeal");
        data["revision_info"]["repeal_date"] = json!("2026-11-20");
        data["revision_info"]["remain_in_force"] = json!(true);
        data["revision_info"]["current_revision_status"] = json!("Repeal");
        axum::Json(data).into_response()
    })
    .await;
    let report = call(
        &client,
        "verify_claim",
        json!({
            "lookup":[format!("{REVISION}#2")],"mode":"external","sources":["egov"],
            "query":"行政運営における公正の確保"
        }),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let record = &report["official_records"][0];
    assert_eq!(record["metadata"]["repeal_status"], "Repeal");
    assert_eq!(record["metadata"]["repeal_processed_on"], "2026-11-20");
    assert_eq!(record["metadata"]["remain_in_force"], "true");
    assert_eq!(record["url"], ARTICLE.replace("Article_1", "Article_2"));
    assert_eq!(
        report["verification"]["exact_mentions"],
        json!([record["url"]])
    );
    assert_eq!(report["verification"]["verdict"], "needs_review");
}

#[tokio::test]
async fn compare_general_landing_pages_with_versioned_public_examples() {
    let (client,requests)=engines(&["egov","worldbank","yacy"],|uri,_| match uri.path() {
        "/yacysearch.json"=>{
            let result=if query(&uri)["query"]=="行政手続法" {
                json!({"title":"行政手続法","link":"https://laws.e-gov.go.jp/law/405AC0000000088"})
            } else {
                json!({"title":"Population, total - Japan","link":"https://data.worldbank.org/indicator/SP.POP.TOTL?locations=JP"})
            };
            axum::Json(json!({"channels":[{"items":[result]}]})).into_response()
        }
        "/api/2/laws"=>axum::Json(json!({"total_count":1,"count":1,"laws":[law()]})).into_response(),
        "/api/2/law_data/405AC0000000088_20260724_508AC0000000066"=>axum::Json(article()).into_response(),
        "/v2/country/JPN/indicator/SP.POP.TOTL"=>axum::Json(observation(json!(124516650))).into_response(),
        _=>StatusCode::BAD_REQUEST.into_response()
    }).await;
    let caps = call(&client, "get_capabilities", json!({})).await;
    assert_eq!(
        caps["discovery"]["official_sources"],
        json!(["egov", "worldbank"])
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    for (source, query, expected, id, version) in [
        ("egov", "行政手続法", ARTICLE, REVISION, REVISION),
        (
            "worldbank",
            "Japan population 2023",
            INDICATOR_URL,
            OBSERVATION,
            "2026-12-16",
        ),
    ] {
        let mut before = requests.load(Ordering::SeqCst);
        for category in ["general", source] {
            let start = std::time::Instant::now();
            let result = call(
                &client,
                "search",
                json!({"query":query,"mode":"external","categories":[category]}),
            )
            .await;
            let count = requests.load(Ordering::SeqCst);
            eprintln!(
                "comparison {source} {category} requests={} elapsed_us={}",
                count - before,
                start.elapsed().as_micros()
            );
            assert_eq!(count - before, 1);
            before = count;
            let rows = result["results"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows.iter().any(|row| row["url"] == expected
                    && row["metadata"]
                        .as_str()
                        .is_some_and(|s| s.contains(version))),
                category == source
            );
        }
        let start = std::time::Instant::now();
        let result = call(
            &client,
            "research_sources",
            json!({"mode":"external","lookup":[id],"sources":[source]}),
        )
        .await;
        let count = requests.load(Ordering::SeqCst);
        eprintln!(
            "comparison {source} lookup requests={} elapsed_us={}",
            count - before,
            start.elapsed().as_micros()
        );
        assert_eq!(count - before, usize::from(source == "egov"));
        let record = &result["official_records"][0];
        assert_eq!(record["url"], expected);
        assert_eq!(record["version"], version);
    }
}

#[tokio::test]
async fn redirected_responses_cannot_impersonate_a_specific_official_record() {
    let (client, requests) = engines(&["egov"], |uri, _| {
        if uri.path() == "/alternate" {
            axum::Json(article()).into_response()
        } else {
            (StatusCode::FOUND, [("location", "/alternate")]).into_response()
        }
    })
    .await;
    let report = call(
        &client,
        "research_sources",
        json!({"mode":"external","sources":["egov"],"lookup":[REVISION]}),
    )
    .await;
    assert!(requests.load(Ordering::SeqCst) <= 2);
    assert!(report.get("official_records").is_none());
    assert_eq!(report["comparison"]["egov"]["status"], "error");
}
