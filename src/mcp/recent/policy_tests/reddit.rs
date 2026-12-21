// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

fn post(id: &str) -> Value {
    json!({"kind":"t3","data":{
        "id":id,"name":format!("t3_{id}"), "subreddit":"sample", "title":format!("Sample post {id}"),
        "selftext":"", "is_self":false, "url_overridden_by_dest":"https://article.example/story",
        "created_utc":Utc::now().timestamp(),"permalink":format!("/r/sample/comments/{id}/sample/"),"score":15,"num_comments":8
    }})
}

fn listing(children: Vec<Value>) -> Value {
    json!({"kind":"Listing","data":{"children":children,"after":null}})
}

#[tokio::test]
async fn reddit_public_links_and_post_lookup_keep_the_linked_article_separate() {
    let urls = [
        "https://www.reddit.com/r/sample/comments/ab123/news/",
        "https://old.reddit.com/r/sample/comments/ab123/news/?ref=share",
        "https://redd.it/ab123",
        "https://www.reddit.com/r/sample/comments/ab123/news/c4/",
        "https://www.reddit.com/r/sample/",
        "https://www.reddit.com/",
    ];
    let web = discover(&urls).await;
    let out=call(&web,"search",json!({"query":"sample","mode":"external","limit":10,"include_domains":["reddit.com","redd.it"]})).await;
    let links = out["results"].as_array().unwrap();
    assert_eq!(links.len(), 4);
    let kinds: BTreeSet<_> = links
        .iter()
        .map(|item| item["social"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from(["post", "comment", "community", "site"])
    );
    let (mut server, requests) = fixture(|uri, headers| {
        assert_eq!(headers["authorization"], "Bearer synthetic-reddit-secret");
        assert_eq!(headers["user-agent"], TEST_AGENT);
        assert_eq!(uri.path(), "/oauth.reddit.com/api/info");
        assert_eq!(query(&uri)["id"], "t3_ab123");
        axum::Json(listing(vec![post("ab123")])).into_response()
    })
    .await;
    server.direct = false;
    let observer = server.clone();
    let client = connect(server).await;
    let out = call(
        &client,
        "research_sources",
        json!({
            "mode":"external","sources":["reddit"],
            "lookup":[urls[0],urls[1],urls[2],"ab123","t3_ab123"]
        }),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let item = &out["timeline"][0];
    assert_eq!(item["evidence"], "provider_metadata");
    assert_eq!(
        item["url"],
        "https://www.reddit.com/r/sample/comments/ab123/sample/"
    );
    assert_eq!(item["snippet"], "");
    assert!(!observer.can_fetch(item["url"].as_str().unwrap()));
    assert!(!observer.can_fetch("https://article.example/story"));
    assert_eq!(
        item["details"]["outbound_url"],
        "https://article.example/story"
    );
    assert_eq!(item["details"]["comment_count"], 8);
    assert!(item["details"]["comments"].is_null());
    assert_eq!(item["engagement"]["reddit"]["score"], 15);
}

fn comment(id: &str, parent: &str, body: &str, children: Vec<Value>) -> Value {
    json!({"kind":"t1","data":{
        "id":id,"name":format!("t1_{id}"),"link_id":"t3_ab123","parent_id":parent,
        "permalink":format!("/r/sample/comments/ab123/sample/{id}/"),
        "body":body,"created_utc":Utc::now().timestamp(),
        "replies":if children.is_empty(){json!("")}else{listing(children)}
    }})
}

#[tokio::test]
async fn comments_are_opt_in_cited_and_bounded_with_parent_context() {
    let (mut server, requests) = fixture(|uri, _| {
        assert_eq!(uri.path(), "/oauth.reddit.com/comments/ab123");
        let params = query(&uri);
        assert_eq!(params["depth"], "3");
        assert_eq!(params["limit"], "20");
        let mut root = post("ab123");
        root["data"]["is_self"] = json!(true);
        root["data"]["selftext"] = json!("The original thread body.");
        let nested = comment(
            "c3",
            "t1_c2",
            "Third comment",
            vec![comment("c4", "t1_c3", "out-of-scope text", vec![])],
        );
        let reply = comment("c2", "t1_c1", "First reply", vec![nested]);
        let top = comment("c1", "t3_ab123", "Top comment", vec![reply]);
        let removed = comment("c5", "t3_ab123", "[deleted]", vec![]);
        let unrelated = comment("c6", "t3_another", "unrelated text", vec![]);
        let more = json!({"kind":"more","data":{"count":2,"children":["c7","c8"]}});
        axum::Json(json!([
            listing(vec![root]),
            listing(vec![top.clone(), removed, unrelated, top, more])
        ]))
        .into_response()
    })
    .await;
    server.direct = false;
    let observer = server.clone();
    let client = connect(server).await;
    let out = call(
        &client,
        "research_sources",
        json!({"mode":"external","sources":["reddit"],"lookup":["ab123"],"comments":true}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(out["comparison"]["reddit"]["articles"], 1);
    let item = &out["timeline"][0];
    assert_eq!(item["evidence"], "provider_body");
    assert_eq!(item["snippet"], "The original thread body.");
    let details = &item["details"];
    assert_eq!(details["id"], "ab123");
    assert_eq!(details["comment_count"], 8);
    assert_eq!(details["comments"]["retrieved"], 3);
    assert_eq!(details["comments"]["has_more"], true);
    assert_eq!(details["comments"]["deleted"], 1);
    let comments = details["comments"]["items"].as_array().unwrap();
    assert_eq!(comments.len(), 3);
    assert_eq!(comments[0]["parent_id"], "t3_ab123");
    assert_eq!(comments[1]["parent_id"], "t1_c1");
    assert_eq!(comments[1]["body"], "First reply");
    assert_eq!(
        comments[1]["url"],
        "https://www.reddit.com/r/sample/comments/ab123/sample/c2/"
    );
    assert_eq!(comments[2]["depth"], 3);
    assert!(!observer.can_fetch(comments[1]["url"].as_str().unwrap()));
    for absent in [
        "out-of-scope text",
        "unrelated text",
        "[deleted]",
        "article.example",
    ] {
        assert!(!out.to_string().contains(absent));
    }
}

#[tokio::test]
async fn reddit_needs_approval_oauth_and_a_descriptive_user_agent() {
    let (server, requests) = fixture(|_, _| StatusCode::OK.into_response()).await;
    for (key, invalid, reason) in [
        ("XYZ_REDDIT_TOKEN", "", "missing_credentials"),
        ("XYZ_REDDIT_USER_AGENT", "", "invalid_user_agent"),
        (
            "XYZ_REDDIT_USER_AGENT",
            "XYZSearch/1.0",
            "invalid_user_agent",
        ),
        ("XYZ_ALLOW_REDDIT", "0", "approval_required"),
    ] {
        let mut session = server.clone();
        let mut config = Providers::read(|name| {
            if name == key {
                Some(invalid.into())
            } else {
                approved(name)
            }
        });
        config.origin = server.providers.origin.clone();
        session.providers = config;
        let client = connect(session).await;
        let caps = call(&client, "get_capabilities", json!({})).await;
        assert_eq!(caps["providers"]["reddit"]["reason"], reason);
        let result = call(
            &client,
            "research_sources",
            json!({"mode":"external","sources":["reddit"],"lookup":["ab123"]}),
        )
        .await;
        assert_eq!(result["comparison"]["reddit"]["warning"], reason);
        assert_eq!(result["comparison"]["reddit"]["requests"], 0);
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn paged_search_deduplicates_and_preserves_partial_success() {
    let (server, requests) = fixture(|uri, _| {
        assert_eq!(uri.path(), "/oauth.reddit.com/search");
        let params = query(&uri);
        assert_eq!(params["sort"], "new");
        assert_eq!(params["type"], "link");
        assert_eq!(params["limit"], "10");
        let second = params.get("after").map(String::as_str);
        let q = &params["q"];
        if q == "throttled" && second.is_some() {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "30")],
                "stop",
            )
                .into_response();
        }
        let mut data = if let Some(after) = second {
            assert_eq!(after, "t3_ab123");
            let mut removed = post("gone");
            removed["data"]["selftext"] = json!("[removed]");
            removed["data"]["title"] = json!("do-not-retain");
            let mut page = listing(vec![post("ab123"), post("ef567"), removed]);
            page["data"]["after"] = json!("t3_gone");
            page
        } else {
            let mut page = listing(vec![post("ab123")]);
            page["data"]["after"] = json!("t3_ab123");
            page
        };
        if q == "short" {
            data["data"]["after"] = Value::Null;
        }
        (
            [(
                "x-ratelimit-remaining",
                if q == "limited" { "0.0" } else { "97.0" },
            )],
            axum::Json(data),
        )
            .into_response()
    })
    .await;
    let client = connect(server).await;
    for (topic, pages, attempted, articles, warning) in [
        ("sample", 1, 1, 1, Value::Null),
        ("short", 2, 1, 1, Value::Null),
        ("sample", 2, 2, 2, json!("deleted")),
        ("limited", 2, 1, 1, json!("rate_limited")),
        ("throttled", 2, 2, 1, json!("rate_limited")),
    ] {
        let out = call(
            &client,
            "compare_sources",
            json!({"query":topic,"mode":"external","sources":["reddit"],"reddit_pages":pages}),
        )
        .await;
        assert!(!out.to_string().contains("do-not-retain"));
        let stats = &out["comparison"]["reddit"];
        assert_eq!(stats["warning"], warning);
        assert_eq!(
            stats["status"],
            if warning.is_null() { "ok" } else { "partial" }
        );
        assert_eq!(stats["articles"], articles);
        assert_eq!(stats["requests"], attempted);
        assert_eq!(
            stats["pages"],
            if topic == "throttled" { 1 } else { attempted }
        );
        assert_eq!(stats["page_limit"], pages);
        assert_eq!(stats["has_more"], topic != "short");
        assert_eq!(stats["engagement"]["comments"], articles * 8);
        if topic == "throttled" {
            assert_eq!(stats["retry_after_seconds"], 30);
        }
    }
    assert_eq!(requests.load(Ordering::SeqCst), 7);
}

#[tokio::test]
async fn an_inaccessible_or_removed_thread_is_not_an_empty_success() {
    let (server, requests) = fixture(|uri, _| match query(&uri)["id"].as_str() {
        "t3_hidden" => (
            StatusCode::FORBIDDEN,
            axum::Json(json!({"reason":"private","error":403})),
        )
            .into_response(),
        "t3_missing" => axum::Json(listing(vec![])).into_response(),
        "t3_expired" => StatusCode::UNAUTHORIZED.into_response(),
        "t3_deleted" => {
            let mut removed = post("deleted");
            removed["data"]["selftext"] = json!("[deleted]");
            removed["data"]["title"] = json!("do-not-retain");
            axum::Json(listing(vec![removed])).into_response()
        }
        _ => panic!("unexpected target"),
    })
    .await;
    let client = connect(server).await;
    for (target, warning) in [
        ("hidden", "private"),
        ("missing", "not_found"),
        ("expired", "authentication_failed"),
        ("deleted", "deleted"),
    ] {
        let out = call(
            &client,
            "research_sources",
            json!({"lookup":[target],"mode":"external","sources":["reddit"]}),
        )
        .await;
        assert_eq!(out["comparison"]["reddit"]["warning"], warning);
        assert_eq!(out["comparison"]["reddit"]["status"], "error");
        assert!(!out.to_string().contains("do-not-retain"));
        assert_eq!(out["timeline"].as_array().unwrap().len(), 0);
    }
    assert_eq!(requests.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn invalid_comment_and_pagination_options_stop_before_any_request() {
    let (server, requests) = fixture(|_, _| StatusCode::OK.into_response()).await;
    let client = connect(server).await;
    for params in [
        json!({"query":"cats","sources":["reddit"],"mode":"external","reddit_pages":0}),
        json!({"query":"cats","sources":["reddit"],"mode":"external","reddit_pages":3}),
        json!({"query":"cats","sources":["x"],"mode":"external","reddit_pages":2}),
        json!({"query":"cats","sources":["reddit"],"mode":"external","comments":true}),
        json!({"lookup":["121"],"sources":["x"],"mode":"external","comments":true}),
        json!({"lookup":["ab123"],"sources":["reddit"],"mode":"external","reddit_pages":2}),
        json!({"lookup":["https://www.reddit.com/r/sample/comments/ab123/news/c4/"],"sources":["reddit"],"mode":"external"}),
        json!({"lookup":["https://reddit.com.unrelated.test/r/sample/comments/ab123/news/"],"sources":["reddit"],"mode":"external"}),
    ] {
        let reply = client
            .call_tool(tool("get_timeline", params))
            .await
            .unwrap();
        assert!(reply.is_error.unwrap_or(false));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_removal_on_a_later_page_suppresses_the_earlier_copy() {
    let (server, requests) = fixture(|uri, _| {
        let mut post = post("ab123");
        post["data"]["title"] = json!("stale-content");
        let second = query(&uri).contains_key("after");
        if second {
            post["data"]["removed_by_category"] = json!("moderator");
        }
        let mut page = listing(vec![post]);
        if !second {
            page["data"]["after"] = json!("t3_ab123");
        }
        axum::Json(page).into_response()
    })
    .await;
    let client = connect(server).await;
    let out = call(
        &client,
        "research_sources",
        json!({"query":"sample","mode":"external","sources":["reddit"],"reddit_pages":2}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(out["comparison"]["reddit"]["warning"], "deleted");
    assert_eq!(out["comparison"]["reddit"]["articles"], 0);
    assert!(!out.to_string().contains("stale-content"));
}

#[tokio::test]
async fn excess_comments_are_never_requested_again() {
    let (server, requests) = fixture(|_, _| {
        let replies = (0..25)
            .map(|i| comment(&format!("c{i}"), "t3_ab123", &"body ".repeat(120), vec![]))
            .collect();
        axum::Json(json!([listing(vec![post("ab123")]), listing(replies)])).into_response()
    })
    .await;
    let client = connect(server).await;
    let out = call(
        &client,
        "get_timeline",
        json!({"mode":"external","sources":["reddit"],"lookup":["ab123"],"comments":true}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let comments = &out["timeline"][0]["details"]["comments"];
    assert_eq!(comments["retrieved"], 20);
    assert_eq!(comments["has_more"], true);
    assert_eq!(comments["items"][0]["truncated"], true);
}

#[tokio::test]
async fn accessible_replies_survive_deleted_parents_without_preserving_their_identifiers() {
    let (server, requests) = fixture(|_, _| {
        let reply = comment(
            "c2",
            "t1_removed123",
            "Visible reply",
            vec![comment("c3", "t1_c2", "Nested reply", vec![])],
        );
        let mut removed = comment("removed123", "t3_ab123", "Removed text", vec![reply]);
        removed["data"]["removed_by_category"] = json!("moderator");
        axum::Json(json!([
            listing(vec![post("ab123")]),
            listing(vec![removed])
        ]))
        .into_response()
    })
    .await;
    let client = connect(server).await;
    let out = call(
        &client,
        "research_sources",
        json!({"mode":"external","sources":["reddit"],"lookup":["ab123"],"comments":true}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let sample = &out["timeline"][0]["details"]["comments"];
    assert_eq!(sample["retrieved"], 2);
    assert_eq!(sample["deleted"], 1);
    assert_eq!(sample["has_more"], false);
    assert_eq!(sample["items"][0]["depth"], 2);
    assert_eq!(sample["items"][0]["body"], "Visible reply");
    assert!(sample["items"][0]["parent_id"].is_null());
    assert_eq!(sample["items"][1]["parent_id"], "t1_c2");
    assert_eq!(sample["items"][1]["depth"], 3);
    assert!(!out.to_string().contains("removed123"));
    assert!(!out.to_string().contains("Removed text"));
}

#[tokio::test]
async fn a_shared_post_keeps_the_earliest_observation_and_attributed_publication_date() {
    let today = Utc::now().date_naive();
    let previous = today.pred_opt().unwrap();
    let (mut server, requests) = fixture(move |uri, _| match uri.path() {
        "/oauth.reddit.com/search" => axum::Json(listing(vec![post("ab123")])).into_response(),
        "/yacysearch.json" => axum::Json(json!({"channels":[{"items":[{
            "link":"https://redd.it/ab123","title":"Earlier discovery of sample post",
            "description":"Public search snippet","pubDate":format!("{previous}T17:00:00Z")
        }]}]}))
        .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    })
    .await;
    let mut engine = crate::settings::EngineConfig::new("web", "yacy", "ya", &["general"]);
    engine.base_url = server.providers.origin.clone();
    let mut settings = (*server.searcher.settings).clone();
    settings.engines = vec![engine];
    server.searcher = Arc::new(Searcher::new(settings).unwrap());
    let client = connect(server).await;
    let out = call(
        &client,
        "get_timeline",
        json!({"mode":"external","query":"sample","sources":["web","reddit"],"days":3}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        out["comparison"]["web"]["observed_start"],
        previous.to_string()
    );
    assert_eq!(
        out["comparison"]["reddit"]["observed_start"],
        today.to_string()
    );
    assert_eq!(out["timeline"].as_array().unwrap().len(), 1);
    let article = &out["timeline"][0];
    assert_eq!(article["date"], previous.to_string());
    assert_eq!(article["source_dates"]["web"], previous.to_string());
    assert_eq!(article["source_dates"]["reddit"], today.to_string());
    assert_eq!(article["details"]["provider"], "reddit");
    assert_eq!(article["title"], "Sample post ab123");
    assert_eq!(article["engagement"]["reddit"]["score"], 15);
    assert_eq!(out["trends"][previous.to_string()], 1);
    assert!(out["trends"].get(today.to_string()).is_none());
}
