// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

#[tokio::test]
async fn local_and_web_x_discovery_preserves_distinct_ids_and_domain_filters() {
    use crate::{engine::EngineItem, results::ResultContainer};
    let links = [
        "https://twitter.com/sample/status/8123?s=1",
        "https://x.com/sample/status/8123",
        "https://twitter.com/sample/status/8900",
        "https://x.com/",
        "https://x.com/sample",
        "https://x.com.unrelated.test/sample/status/8123",
    ];
    let mut local = ResultContainer::new();
    for (i, url) in links[..3].iter().enumerate() {
        local.extend(
            "local_index",
            1.0,
            vec![EngineItem::Result(SearchResult::new(
                *url,
                format!("Entry {i}"),
            ))],
        );
    }
    local.close(|_| 1.0, &[], 0.0, "", 0.0);
    assert_eq!(local.ordered().len(), 2);
    let client = discover(&links).await;
    let out=call(&client,"search",json!({"query":"sample","mode":"external","include_domains":["x.com","twitter.com"],"limit":10})).await;
    let results = out["results"].as_array().unwrap();
    assert_eq!(results.len(), 4, "{out}");
    let mut kinds = BTreeMap::new();
    for item in results {
        let link = &item["social"];
        assert_eq!(link["provider"], "x");
        assert_eq!(link["evidence"], "url_only");
        *kinds.entry(link["kind"].as_str().unwrap()).or_insert(0) += 1;
    }
    assert_eq!(
        kinds,
        BTreeMap::from([("post", 2), ("account", 1), ("site", 1)])
    );
    let scoped = call(
        &client,
        "search",
        json!({"query":"sample","mode":"external","include_domains":["x.com"],"limit":10}),
    )
    .await;
    let posts: Vec<_> = scoped["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["social"]["kind"] == "post")
        .collect();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["social"]["id"], "8123");
    assert_eq!(posts[0]["url"], links[1]);
}

#[tokio::test]
async fn x_lookup_uses_one_explicit_id_and_preserves_the_supplied_text() {
    let text = "A public statement. ".repeat(14);
    let expected = text.clone();
    let (server,requests)=fixture(move |uri,headers|{
        assert_eq!(uri.path(),"/api.x.com/2/tweets/8123");
        assert_eq!(headers["authorization"],"Bearer synthetic-x-secret");
        let params=query(&uri);
        assert!(!params.contains_key("query"));
        assert!(!params.contains_key("start_time"));
        assert_eq!(params["expansions"],"author_id");
        axum::Json(json!({
            "data":{"id":"8123","text":text,"created_at":"2022-04-05T07:12:00Z","author_id":"100",
                "public_metrics":{"like_count":9,"reply_count":0,"retweet_count":2}},
            "includes":{"users":[{"id":"100","name":"Sample account","username":"sample","profile_image_url":"https://pbs.twimg.com/profile_images/sample.png"}]}
        })).into_response()
    }).await;
    let mut server = server;
    server.direct = false;
    let observer = server.clone();
    let client = connect(server).await;
    let result=call(&client,"research_sources",json!({
        "mode":"external","sources":["x"],"lookup":["8123","https://x.com/sample/status/8123","https://twitter.com/sample/status/8123?tracking=discard"]
    })).await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let stats = &result["comparison"]["x"];
    assert_eq!(stats["operation"], "lookup");
    assert_eq!(stats["status"], "ok");
    assert_eq!(stats["requests"], 1);
    assert!(stats["effective_start"].is_null());
    assert_eq!(stats["observed_start"], "2022-04-05");
    let article = &result["timeline"][0];
    assert_eq!(article["url"], "https://x.com/sample/status/8123");
    assert_eq!(article["evidence"], "provider_body");
    assert!(!observer.can_fetch(article["url"].as_str().unwrap()));
    assert_eq!(article["title"], expected);
    assert_eq!(article["details"]["author"]["handle"], "@sample");
    assert_eq!(article["details"]["published_at"], "2022-04-05T07:12:00Z");
    assert_eq!(article["engagement"]["x"]["likes"], 9);
    assert!(!result.to_string().contains("discard"));
    assert!(!result.to_string().contains("synthetic-"));
}

#[tokio::test]
async fn x_recent_respects_the_seven_day_utc_boundary_without_archive_fallback() {
    let today = Utc::now().date_naive();
    let (server, requests) = fixture(move |uri, _| {
        let params = query(&uri);
        assert_eq!(uri.path(), "/api.x.com/2/tweets/search/recent");
        assert_eq!(params["max_results"], "10");
        let days: i64 = params["query"]
            .strip_prefix("day ")
            .unwrap()
            .parse()
            .unwrap();
        let start = today - chrono::Duration::days(days.min(7) - 1);
        assert_eq!(params["start_time"], format!("{start}T00:00:00Z"));
        (
            [("x-rate-limit-remaining", "3")],
            axum::Json(json!({
                "meta":{"result_count":0}
            })),
        )
            .into_response()
    })
    .await;
    let client = connect(server).await;
    for days in [1, 7, 8, 30] {
        let out = call(
            &client,
            "get_timeline",
            json!({
                "query":format!("day {days}"),"mode":"external","sources":["x"],"days":days
            }),
        )
        .await;
        let stats = &out["comparison"]["x"];
        assert_eq!(stats["operation"], "search");
        assert_eq!(stats["status"], "empty");
        assert_eq!(stats["requests"], 1);
        assert_eq!(stats["usage"], "pay_per_use");
        assert_eq!(stats["rate_limit_remaining"], 3);
        assert_eq!(
            stats["warning"],
            if days > 7 {
                json!("recent_window_only")
            } else {
                Value::Null
            }
        );
    }
    assert_eq!(requests.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn x_rejects_misdirected_lookups_and_suppresses_unavailable_posts() {
    let (server,requests)=fixture(|uri,_|{
        match uri.path().rsplit('/').next().unwrap() {
            "10" => axum::Json(json!({"errors":[{"type":"https://api.x.com/2/problems/resource-not-found","resource_id":"10"}]})).into_response(),
            "11" => (StatusCode::FORBIDDEN,"forbidden").into_response(),
            "12" => (StatusCode::GONE,"removed").into_response(),
            "13" => axum::Json(json!({"data":{"id":"13","text":"restricted-text","author_id":"1","created_at":"2026-01-01T00:00:00Z"},"includes":{"users":[{"id":"1","protected":true}]}})).into_response(),
            "14" => axum::Json(json!({"data":{"id":"15","text":"restricted-text","created_at":"2026-01-01T00:00:00Z"}})).into_response(),
            "15" => (StatusCode::TOO_MANY_REQUESTS,"throttled").into_response(),
            _ => panic!("unexpected target")
        }
    }).await;
    let client = connect(server).await;
    for bad in [
        json!(["https://x.com/"]),
        json!(["https://x.com/person"]),
        json!(["https://x.com.invalid/u/status/10"]),
        json!(["https://unknown@x.com/u/status/10"]),
        json!(["https://x.com:9000/u/status/10"]),
        json!(["10", "11"]),
        json!(["10?a=b"]),
        json!(["0"]),
        json!(["12345678901234567890"]),
    ] {
        let result = client
            .call_tool(tool(
                "research_sources",
                json!({"lookup":bad,"mode":"external","sources":["x"]}),
            ))
            .await
            .unwrap();
        assert!(result.is_error.unwrap_or(false));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    for (id, warning) in [
        ("10", "not_found"),
        ("11", "access_denied"),
        ("12", "deleted"),
        ("13", "private"),
        ("14", "invalid_response"),
        ("15", "rate_limited"),
    ] {
        let out = call(
            &client,
            "research_sources",
            json!({"lookup":[id],"mode":"external","sources":["x"]}),
        )
        .await;
        assert_eq!(out["comparison"]["x"]["warning"], warning);
        assert_eq!(out["comparison"]["x"]["status"], "error");
        assert!(out["timeline"].as_array().unwrap().is_empty());
        assert!(!out.to_string().contains("restricted-text"));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn a_public_url_never_becomes_a_paid_keyword_search() {
    let (server, requests) = fixture(|_, _| StatusCode::OK.into_response()).await;
    let client = connect(server).await;
    let url = "https://x.com/sample/status/8123";
    for params in [
        json!({"query":url,"mode":"external","sources":["x"]}),
        json!({"lookup":[url],"mode":"external"}),
        json!({"lookup":[url],"mode":"local","sources":["x"]}),
        json!({"lookup":[url],"mode":"external","sources":["x","web"]}),
        json!({"lookup":[url],"query":"new topic","mode":"external","sources":["x"]}),
    ] {
        let result = client
            .call_tool(tool("research_sources", params))
            .await
            .unwrap();
        assert!(result.is_error.unwrap_or(false));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}
