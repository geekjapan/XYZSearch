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
