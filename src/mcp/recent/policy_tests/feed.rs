// SPDX-License-Identifier: AGPL-3.0-or-later
//! The search engine, feeds and any unintended requests all hit this fixture.
use super::*;
use std::{sync::Mutex, time::Instant};

const JP: &str = "http://tech.example/feed";
const EN: &str = "http://post.example/profile/rss";
const RELAY: &str = "http://reader.example/rss";
const ARTICLE: &str = "http://tech.example/ja/rust";
const POST: &str = "http://post.example/profile/post/abc";

type Hits = Arc<Mutex<Vec<String>>>;

async fn site() -> (McpServer, Hits) {
    let hits = Hits::default();
    let log = hits.clone();
    let app = Router::new().fallback(get(move |uri: Uri, headers: HeaderMap| {
        log.lock().unwrap().push(uri.path().to_owned());
        async move {
            assert!(!headers.contains_key("authorization"));
            assert!(!headers.contains_key("cookie"));
            response(uri)
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut settings = Settings::defaults();
    let mut engine = crate::settings::EngineConfig::new("yacy", "yacy", "yc", &["general"]);
    engine.base_url = Some(format!("http://{addr}"));
    settings.engines = vec![engine];
    settings.search.local_index_path.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.embedding_url.clear();
    settings.search.site_scoped_retry = false;
    settings.outgoing.retries = 0;
    settings.outgoing.host_spacing_overrides.clear();
    let mut server = McpServer::with_page_overrides(
        Arc::new(Searcher::new(settings).unwrap()),
        &[
            "tech.example",
            "post.example",
            "reader.example",
            "other.example",
        ]
        .map(|name| (name.into(), addr)),
    )
    .unwrap();
    server.tool_router = McpServer::profile_router("full").unwrap();
    server.direct = true;
    (server, hits)
}

fn response(uri: Uri) -> Response {
    let today = Utc::now().date_naive();
    let yesterday = today.pred_opt().unwrap();
    if uri.path() == "/yacysearch.json" {
        return axum::Json(json!({"channels":[{"items":[
            {"title":"Rust web hit","link":"https://web.example/doc",
                "description":"Web snippet","pubDate":format!("{today}T00:00:00Z")}
        ]}]}))
        .into_response();
    }
    assert!(uri.query().is_none());
    let xml = match uri.path() {
        "/robots.txt" => return "User-agent: *\nDisallow: /blocked\n".into_response(),
        "/feed" => format!(
            r#"<feed xmlns="http://www.w3.org/2005/Atom"
          xmlns:at="http://purl.org/atompub/tombstones/1.0" xml:lang="ja">
          <entry><id>urn:tech:1</id><title>Rust 入門 改訂版</title><link href="/ja/rust"/>
             <published>{yesterday}T01:00:00Z</published><updated>{today}T01:00:00Z</updated>
             <summary>改訂版の目次</summary><content>full-canary</content></entry>
          <entry><id>urn:tech:1</id><title>Rust 入門</title><link href="/ja/rust"/>
             <published>{yesterday}T01:00:00Z</published><updated>{yesterday}T01:00:00Z</updated></entry>
          <entry xml:lang="en"><id>urn:tech:1</id><title>Rust guide</title><link href="/en/rust"/>
             <published>{today}T01:00:00Z</published></entry>
          <entry><id>urn:tech:2</id><title>Rust deleted-canary</title>
             <link href="/deleted"/><published>{today}T01:00:00Z</published></entry>
          <entry><title>Rust unknown</title><link href="/unknown"/><updated>{today}T01:00:00Z</updated></entry>
          <entry><title>Rust old</title><link href="/old"/><published>2000-01-01</published></entry>
          <entry><title>Another topic</title><link href="/skip"/><published>{today}</published></entry>
          <at:deleted-entry ref="urn:tech:2" when="{today}T02:00:00Z"/>
          <link rel="next" href="http://other.example/next"/>
        </feed>"#
        ),
        "/profile/rss" => format!(
            r#"<rss><channel><language>en</language><item>
           <guid isPermaLink="false">at://did:plc:sample/app.bsky.feed.post/abc</guid>
           <link>{POST}</link><pubDate>{today}T01:00:00Z</pubDate>
           <description><![CDATA[<p>Rust release <a href="http://other.example/ref">notes</a></p>]]></description>
        </item></channel></rss>"#
        ),
        "/rss" => format!(
            r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
            xmlns="http://purl.org/rss/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/">
            <channel rdf:about="http://reader.example/"><title>Bookmarks</title></channel>
            <item rdf:about="{ARTICLE}"><title>Rust bookmark</title>
              <link>{ARTICLE}?utm_source=bookmark</link><dc:date>{today}T02:00:00Z</dc:date>
              <description>bookmark-canary</description></item>
            <item rdf:about="https://else.example/doc"><title>Rust 記事</title>
              <link>https://else.example/doc</link><dc:date>{today}T02:00:00Z</dc:date></item>
        </rdf:RDF>"#
        ),
        "/login" => return (StatusCode::UNAUTHORIZED, "login-canary").into_response(),
        "/denied" => return (StatusCode::FORBIDDEN, "denied-canary").into_response(),
        "/gone" => return (StatusCode::GONE, "gone-canary").into_response(),
        "/challenge" => {
            return ([("cf-mitigated", "challenge")], "challenge-canary").into_response();
        }
        "/rate" => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "0")],
                "rate-canary",
            )
                .into_response();
        }
        "/away" => {
            return axum::response::Redirect::temporary("http://other.example/not-a-target")
                .into_response();
        }
        "/editions" => return ([
            ("content-type","application/atom+xml"),
            ("x-robots-tag","max-snippet: 4")
        ],format!(r#"<feed xmlns="http://www.w3.org/2005/Atom" xmlns:at="http://purl.org/atompub/tombstones/1.0">
            <entry xml:lang="ja"><id>urn:item:4</id><title>Rust 学習</title><link href="/shared"/>
               <summary>先頭四字hidden-canary</summary><published>{today}T09:00:00+09:00</published></entry>
            <at:deleted-entry ref="urn:item:5" when="{yesterday}T12:00:00Z"/>
            <entry xml:lang="en"><id>urn:item:5</id><title>Rust guide</title><link href="/shared"/>
               <published>{today}</published><updated>{today}T00:00:00Z</updated></entry>
            <entry xml:lang="en-US"><id>urn:item:5</id><title>Rust guide (older)</title><link href="/shared"/>
               <published>{today}</published><updated>{yesterday}T17:00:00Z</updated></entry>
            <entry><id>urn:item:6</id><title>Rust copy</title><link href="https://web.example/doc?utm_source=feed"/>
               <summary>cross-origin-canary</summary><published>{today}</published></entry>
            <entry><title>Rust link</title><link href="https://x.com/example/status/1234"/>
               <summary>social-canary</summary><published>{today}</published></entry>
        </feed>"#)).into_response(),
        "/relay-editions" => format!(r#"<feed>
            <entry xml:lang="ja"><id>urn:external:ja</id><title>Rust リリース</title>
            <link href="http://tech.example/releases"/><published>{yesterday}</published></entry>
            <entry xml:lang="en"><id>urn:external:en</id><title>Rust release</title>
            <link href="http://tech.example/releases"/><published>{yesterday}</published></entry>
            <entry><id>urn:external:ambiguous</id><title>Rust ambiguous-canary</title>
            <link href="http://tech.example/releases"/><published>{today}</published></entry>
        </feed>"#),
        "/native-editions" => format!(r#"<feed>
            <entry><id>urn:unknown</id><title>Rust unknown-canary</title>
            <link href="/releases"/><published>{today}</published><updated>{today}T10:00:00Z</updated></entry>
            <entry xml:lang="ja"><id>urn:native:ja</id><title>Rust 更新履歴</title>
            <link href="/releases"/><published>{yesterday}</published></entry>
            <entry xml:lang="en"><id>urn:native:en</id><title>Rust changelog</title>
            <link href="/releases"/><published>{yesterday}</published></entry>
        </feed>"#),
        "/overflow" => {
            let mut items=vec![json!({"title":"irrelevant"});1000];
            items.push(json!({"title":"Rust","date_published":today.to_string(),"url":"http://tech.example/over"}));
            return ([("content-type","application/feed+json")],json!({"items":items}).to_string()).into_response();
        }
        "/many" => {
            let items:Vec<_>=(0..12).map(|i|json!({
              "id":i.to_string(),"title":"Rust", "summary":"hidden-canary",
              "date_published":today.to_string(),"url":format!("http://tech.example/item/{i}"),
              "content_html":"full-canary"
            })).collect();
            return (
                [
                    ("content-type", "application/feed+json"),
                    ("x-robots-tag", "noindex,nosnippet"),
                ],
                json!({"items":items,"next_url":"http://other.example/next"}).to_string(),
            )
                .into_response();
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([("content-type", "application/xml")], xml).into_response()
}

fn sample() -> Value {
    json!({"mode":"external","sources":["web","feed"],"query":"Rust",
        "feed_urls":[RELAY,JP,EN,JP]})
}

#[tokio::test]
async fn feeds_supplement_search_once_per_edition_with_source_and_revision() {
    let (server, hits) = site().await;
    let client = connect(server).await;
    let out = call(&client, "research_sources", sample()).await;
    let stats = &out["comparison"]["feed"];
    assert_eq!(stats["requests"], 3, "{out}");
    assert_eq!(stats["articles"], 4, "{out}");
    assert_eq!(stats["undated_excluded"], 1);
    assert_eq!(stats["outside_window"], 1);
    assert_eq!(stats["feeds"][1]["deleted"], 1);
    assert_eq!(stats["feeds"][1]["source_url"], JP);
    assert!(stats["feeds"][1]["retrieved_at"].is_string());
    let rows = out["timeline"].as_array().unwrap();
    assert_eq!(rows.len(), 5, "{out}");
    let find = |url: &str| rows.iter().find(|r| r["url"] == url).unwrap();
    let article = find(ARTICLE);
    assert_eq!(article["title"], "Rust 入門 改訂版");
    assert_eq!(article["snippet"], "改訂版の目次");
    assert_eq!(article["feed_sources"].as_array().unwrap().len(), 2);
    let original = &article["feed_sources"][0];
    assert_eq!(original["source_url"], JP);
    assert_eq!(original["entry_id"], "urn:tech:1");
    assert_eq!(original["language"], "ja");
    assert_eq!(original["scope"], "summary");
    assert_ne!(original["published"], original["updated"]);
    assert_eq!(article["feed_sources"][1]["source_url"], RELAY);
    assert_eq!(
        find("http://tech.example/en/rust")["feed_sources"][0]["language"],
        "en"
    );
    let post = find(POST);
    assert_eq!(post["evidence"], "feed_summary");
    assert_eq!(post["snippet"], "Rust release notes");
    assert_eq!(
        post["feed_sources"][0]["entry_id"],
        "at://did:plc:sample/app.bsky.feed.post/abc"
    );
    assert!(!out.to_string().contains("canary"));
    let mut calls = hits.lock().unwrap().clone();
    calls.sort();
    assert_eq!(
        calls,
        [
            "/feed",
            "/profile/rss",
            "/robots.txt",
            "/robots.txt",
            "/robots.txt",
            "/rss",
            "/yacysearch.json"
        ]
    );
}

#[tokio::test]
#[ignore = "Local comparison. Run with --ignored --nocapture before and after the change."]
async fn measure_feed_sample() {
    let combined = std::env::var_os("XYZ_TEST_COMBINED_FEEDS").is_some();
    let mut times = Vec::new();
    let valid = [
        ARTICLE,
        "http://tech.example/en/rust",
        POST,
        "https://else.example/doc",
        "https://web.example/doc",
    ]
    .map(dedup_key);
    let mut counts = BTreeSet::new();
    for _ in 0..30 {
        let (server, hits) = site().await;
        let client = connect(server).await;
        let mut urls = BTreeSet::new();
        let start = Instant::now();
        let args = if combined {
            sample()
        } else {
            json!({"mode":"external","sources":["web"],"query":"Rust"})
        };
        let report = call(&client, "research_sources", args).await;
        for row in report["timeline"].as_array().unwrap() {
            urls.insert(dedup_key(row["url"].as_str().unwrap()));
        }
        if !combined {
            for url in [RELAY, JP, EN] {
                let result = client
                    .call_tool(tool("get_feed", json!({"url":url,"limit":50})))
                    .await
                    .unwrap();
                if times.is_empty() && result.is_error == Some(true) {
                    eprintln!("get_feed {url} {:?}", result.content);
                }
                if let Some(feed) = result.structured_content {
                    for row in feed["data"].as_array().unwrap() {
                        if row["title"]
                            .as_str()
                            .unwrap()
                            .to_lowercase()
                            .contains("rust")
                            && let Some(day) = row["published"].as_str().and_then(parse_date)
                            && (0..30).contains(&(Utc::now().date_naive() - day).num_days())
                        {
                            urls.insert(dedup_key(row["url"].as_str().unwrap()));
                        }
                    }
                }
            }
        }
        times.push(start.elapsed().as_micros());
        let paths = hits.lock().unwrap().clone();
        let robots = paths.iter().filter(|p| *p == "/robots.txt").count();
        counts.insert((
            urls.iter().filter(|k| valid.contains(k)).count(),
            urls.len(),
            paths.len() - robots,
            robots,
        ));
        client.cancel().await.unwrap();
    }
    times.sort();
    println!(
        "combined={combined} n={} (valid, returned, requests, robots)={counts:?} p50_us={} p95_us={}",
        times.len(),
        times[14],
        times[28]
    );
    if combined {
        assert_eq!(counts, BTreeSet::from([(5, 5, 4, 3)]));
    }
}

#[tokio::test]
async fn metadata_reads_keep_ids_and_dates_without_turning_excerpts_into_articles() {
    let (server, _) = site().await;
    let client = connect(server).await;
    let rss = call(&client, "get_feed", json!({"url":EN})).await;
    assert_eq!(rss["scope"], "metadata");
    assert_eq!(
        rss["data"][0]["entry_id"],
        "at://did:plc:sample/app.bsky.feed.post/abc"
    );
    assert_eq!(rss["data"][0]["language"], "en");
    assert!(!rss.to_string().contains("release"));
    let rdf = call(&client, "get_feed", json!({"url":RELAY})).await;
    assert_eq!(rdf["source_kind"], "rss");
    assert_eq!(rdf["data"][0]["entry_id"], ARTICLE);
    assert!(rdf["data"][0]["published"].as_str().unwrap().ends_with("Z"));
    let atom = call(&client, "get_feed", json!({"url":JP})).await;
    assert!(!atom.to_string().contains("canary"));
    assert!(!atom.to_string().contains("改訂版の目次"));
    assert_eq!(atom["data"][0]["language"], "ja");
    assert_eq!(atom["data"][0]["entry_id"], "urn:tech:1");
}

fn feed_query(paths: &[&str]) -> Value {
    let urls: Vec<_> = paths
        .iter()
        .map(|path| format!("http://tech.example/{path}"))
        .collect();
    json!({"mode":"external","sources":["feed"],"query":"Rust","feed_urls":urls})
}

#[tokio::test]
async fn feeds_need_explicit_sources_and_fresh_read_authority_before_network() {
    for outcome in ["tool_denied", "access_denied", "external_disabled"] {
        let (mut server, hits) = site().await;
        server.remember(std::iter::once(JP.to_owned()));
        match outcome {
            "tool_denied" => {
                server.tool_router.remove_route("get_feed");
                server.tool_router.remove_route("resolve_source");
            }
            "access_denied" => server.direct = false,
            _ => {
                let mut settings = (*server.searcher.settings).clone();
                settings.search.mode = Some(crate::settings::SearchMode::LocalOnly);
                server.searcher = Arc::new(Searcher::new(settings).unwrap());
            }
        }
        let client = connect(server).await;
        let caps = call(&client, "get_capabilities", json!({})).await;
        assert_eq!(caps["discovery"]["feed"], false);
        let out = call(&client, "research_sources", feed_query(&["feed"])).await;
        assert_eq!(out["comparison"]["feed"]["warning"], outcome);
        assert_eq!(out["comparison"]["feed"]["requests"], 0);
        assert!(hits.lock().unwrap().is_empty());
    }
    let (server, hits) = site().await;
    let client = connect(server).await;
    let caps = call(&client, "get_capabilities", json!({})).await;
    assert_eq!(caps["discovery"]["feed"], true);
    for args in [
        json!({"query":"Rust","feed_urls":[JP]}),
        json!({"query":"Rust","mode":"external","feed_urls":[JP]}),
        json!({"query":"Rust","mode":"external","sources":["web","feed"]}),
        json!({"query":"Rust","sources":["feed"],"feed_urls":[JP]}),
        json!({"query":"Rust","mode":"external","sources":["feed","web"],"feed_urls":[JP,"http://tech.example/other?token=bad"]}),
        json!({"query":"Rust","mode":"external","sources":["feed"],"feed_urls":["http://127.0.0.1/no"]}),
        json!({"query":"Rust","mode":"external","sources":["feed"],"feed_urls":[JP,EN,JP,EN,JP]}),
        json!({"mode":"external","sources":["feed"],"feed_urls":[JP],"lookup":[ARTICLE]}),
    ] {
        let result = client
            .call_tool(tool("research_sources", args))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
    }
    assert!(hits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_missing_or_blocked_feed_cannot_fall_back_to_links_or_another_service() {
    let (server, hits) = site().await;
    let client = connect(server).await;
    for (paths, reasons) in [
        (
            ["login", "denied", "gone", "missing"],
            ["login_required", "access_denied", "deleted", "not_found"],
        ),
        (
            ["challenge", "rate", "blocked", "away"],
            [
                "challenge",
                "rate_limited",
                "robots_blocked",
                "access_denied",
            ],
        ),
    ] {
        let out = call(&client, "compare_sources", feed_query(&paths)).await;
        let feeds = &out["comparison"]["feed"]["feeds"];
        assert_eq!(out["comparison"]["feed"]["status"], "error");
        assert!(!out.to_string().contains("canary"));
        for (i, reason) in reasons.iter().enumerate() {
            assert_eq!(feeds[i]["warning"], *reason, "{out}");
        }
        if paths[1] == "rate" {
            assert_eq!(feeds[1]["retry_after_seconds"], 0);
        }
    }
    let all = hits.lock().unwrap().clone();
    let mut bodies: Vec<_> = all
        .iter()
        .filter(|path| path.as_str() != "/robots.txt")
        .map(String::as_str)
        .collect();
    bodies.sort();
    assert_eq!(
        bodies,
        [
            "/away",
            "/challenge",
            "/denied",
            "/gone",
            "/login",
            "/missing",
            "/rate"
        ]
    );
}

#[tokio::test]
async fn a_feed_sample_is_bounded_and_never_verifies_a_claim_about_a_linked_document() {
    let (mut server, hits) = site().await;
    server.tool_router = McpServer::profile_router("research").unwrap();
    let state = server.clone();
    let client = connect(server).await;
    let out = call(&client, "verify_claim", feed_query(&["many", "missing"])).await;
    assert_eq!(out["comparison"]["feed"]["status"], "partial");
    assert_eq!(out["comparison"]["feed"]["has_more"], true);
    assert_eq!(out["timeline"].as_array().unwrap().len(), 10);
    assert_eq!(out["comparison"]["feed"]["result_limit"], 10);
    assert_eq!(out["comparison"]["feed"]["omitted_by_limit"], 2);
    assert_eq!(out["verification"]["exact_mentions"], json!([]));
    assert!(!out.to_string().contains("canary"));
    for row in out["timeline"].as_array().unwrap() {
        assert_eq!(row["snippet"], "");
        assert_eq!(row["evidence"], "feed_metadata");
        assert!(!state.was_returned(row["url"].as_str().unwrap()));
    }
    let mut args = feed_query(&["feed"]);
    args["query"] = json!("Rust https://other.example/not-a-target");
    let out = call(&client, "get_timeline", args).await;
    assert_eq!(out["timeline"], json!([]));
    let out = call(&client, "get_trends", feed_query(&["feed"])).await;
    assert_eq!(out["timeline"].as_array().unwrap().len(), 2);
    assert_eq!(
        hits.lock()
            .unwrap()
            .iter()
            .filter(|u| u.as_str() != "/robots.txt")
            .count(),
        4
    );
}

#[tokio::test]
async fn a_republished_translation_is_distinct_while_search_and_tracking_copies_merge() {
    let (server, hits) = site().await;
    let client = connect(server).await;
    let mut args = feed_query(&["editions"]);
    args["sources"] = json!(["web", "feed"]);
    let out = call(&client, "research_sources", args).await;
    assert!(!out.to_string().contains("canary"));
    let rows = out["timeline"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{out}");
    let web = rows
        .iter()
        .find(|r| r["url"] == "https://web.example/doc")
        .unwrap();
    assert_eq!(web["evidence"], "search_snippet");
    assert_eq!(web["snippet"], "Web snippet");
    assert_eq!(web["feed_sources"][0]["entry_id"], "urn:item:6");
    assert_eq!(web["source_dates"].as_object().unwrap().len(), 2);
    assert_eq!(
        rows.iter().find(|r| r["title"] == "Rust link").unwrap()["evidence"],
        "url_only"
    );
    let editions: Vec<_> = rows
        .iter()
        .filter(|r| r["url"] == "http://tech.example/shared")
        .collect();
    assert_eq!(editions.len(), 2);
    let ja = editions.iter().find(|r| r["title"] == "Rust 学習").unwrap();
    assert_eq!(ja["snippet"], "先頭四字");
    assert_eq!(
        ja["feed_sources"][0]["published"],
        format!("{}T00:00:00Z", ja["date"].as_str().unwrap())
    );
    assert_eq!(out["comparison"]["feed"]["feeds"][0]["deleted"], 0);
    let en = editions
        .iter()
        .find(|r| r["title"] == "Rust guide")
        .unwrap();
    assert_eq!(en["feed_sources"][0]["language"], "en");
    assert_eq!(hits.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn the_extra_row_used_to_detect_more_never_becomes_evidence() {
    let (server, _) = site().await;
    let client = connect(server).await;
    let out = call(&client, "get_trends", feed_query(&["overflow"])).await;
    assert_eq!(out["timeline"], json!([]));
    assert_eq!(out["comparison"]["feed"]["has_more"], true);
    assert_eq!(out["comparison"]["feed"]["feeds"][0]["examined"], 1000);
}

#[tokio::test]
async fn known_editions_survive_relay_only_feeds_and_newer_unlabelled_copies() {
    let (server, _) = site().await;
    let client = connect(server).await;
    let relay = "http://reader.example/relay-editions";
    let native = "http://tech.example/native-editions";
    for feeds in [
        vec![relay],
        vec![native],
        vec![relay, native],
        vec![native, relay],
    ] {
        let mut args = feed_query(&[]);
        args["feed_urls"] = json!(feeds);
        let out = call(&client, "research_sources", args).await;
        let rows = out["timeline"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{out}");
        assert_eq!(out["comparison"]["feed"]["articles"], 2);
        assert!(!out.to_string().contains("canary"));
        for lang in ["ja", "en"] {
            let item = rows
                .iter()
                .find(|r| r["feed_sources"][0]["language"] == lang)
                .unwrap();
            let sources = item["feed_sources"].as_array().unwrap();
            assert_eq!(sources.len(), feeds.len());
            for source in sources {
                let origin = if source["source_url"] == relay {
                    "external"
                } else {
                    "native"
                };
                assert_eq!(source["entry_id"], format!("urn:{origin}:{lang}"));
                assert_eq!(source["language"], lang);
            }
            if feeds.contains(&native) {
                assert_eq!(sources[0]["source_url"], native);
            }
        }
        assert_eq!(out["comparison"]["feed"]["ambiguous_omitted"], feeds.len());
    }
}
