// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

const ID: &str = "AbcDef12-_3";
const OTHER: &str = "abcDef12-_3";
const URLS: [&str; 3] = [
    "https://www.youtube.com/watch?v=AbcDef12-_3&t=42",
    "https://youtu.be/AbcDef12-_3?si=ignored",
    "https://youtube.com/shorts/AbcDef12-_3",
];

fn video(id: &str) -> Value {
    json!({"kind":"youtube#video","id":id,"snippet":{
        "title":"Sample video","publishedAt":"2024-04-01T00:00:00Z",
        "description":"Short public description.","channelTitle":"Sample channel"
    },"status":{"privacyStatus":"public","uploadStatus":"processed"},
    "statistics":{"viewCount":"304","likeCount":"12","commentCount":"2"}})
}

#[tokio::test]
async fn youtube_links_are_discovery_only_and_one_lookup_batches_unique_case_sensitive_ids() {
    let web = discover(&[
        URLS[0],
        URLS[1],
        URLS[2],
        "https://www.youtube.com/@sample",
        "https://www.youtube.com/",
        "https://www.youtube.com/watch?v=short",
        "https://www.youtube.com.unrelated.test/watch?v=AbcDef12-_3",
    ])
    .await;
    let results=call(&web,"search",json!({"query":"sample","mode":"external","include_domains":["youtube.com","youtu.be"],"limit":10})).await;
    let results = results["results"].as_array().unwrap();
    assert_eq!(results.len(), 4);
    let kinds: BTreeSet<_> = results
        .iter()
        .map(|item| item["social"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, BTreeSet::from(["video", "channel", "site", "other"]));
    assert!(
        results
            .iter()
            .all(|item| item["social"]["evidence"] == "url_only")
    );
    let (mut server, requests) = fixture(|uri, headers| {
        assert_eq!(uri.path(), "/youtube.googleapis.com/youtube/v3/videos");
        assert_eq!(headers["x-goog-api-key"], "synthetic-youtube-secret");
        assert!(!headers.contains_key("authorization"));
        let params = query(&uri);
        assert_eq!(params["id"], format!("{ID},{OTHER}"));
        assert_eq!(params["part"], "snippet,statistics,status");
        assert!(!params.contains_key("q"));
        assert!(!params.contains_key("maxResults"));
        axum::Json(json!({"items":[video(ID),video(OTHER)]})).into_response()
    })
    .await;
    server.direct = false;
    let observer = server.clone();
    let client = connect(server).await;
    let out = call(
        &client,
        "research_sources",
        json!({
            "mode":"external","sources":["youtube"],"lookup":[ID,URLS[0],URLS[1],URLS[2],OTHER]
        }),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let stats = &out["comparison"]["youtube"];
    assert_eq!(stats["operation"], "lookup");
    assert_eq!(stats["requests"], 1);
    assert_eq!(stats["articles"], 2);
    assert_eq!(stats["usage"], "videos_list_quota");
    assert_eq!(stats["engagement"], json!({}));
    assert_eq!(out["trends"], json!({}));
    let article = &out["timeline"][0];
    assert_eq!(
        article["url"],
        format!("https://www.youtube.com/watch?v={ID}")
    );
    assert_eq!(article["evidence"], "provider_metadata");
    assert_eq!(article["details"]["id"], ID);
    assert_eq!(article["details"]["statistics"]["views"], 304);
    assert!(article["details"]["captions"].is_null());
    assert!(!observer.can_fetch(article["url"].as_str().unwrap()));
}

#[tokio::test]
async fn non_video_links_invalid_ids_and_ambiguous_urls_never_reach_youtube() {
    let (server, requests) = fixture(|_, _| StatusCode::BAD_REQUEST.into_response()).await;
    let client = connect(server).await;
    for bad in [
        "AbcDef12-_",
        "AbcDef12-_3x",
        "AbcDef12-?3",
        "https://youtube.com/@example",
        "https://youtube.com/channel/AbcDef12-_3",
        "https://video.example/watch?v=AbcDef12-_3",
        "https://youtube.com.example/watch?v=AbcDef12-_3",
        "https://x@youtube.com/watch?v=AbcDef12-_3",
        "https://youtu.be:8090/AbcDef12-_3",
        "https://youtu.be/AbcDef12-_3/extra",
        "https://youtube.com/watch?v=AbcDef12-_3&v=abcDef12-_3",
        "https://youtu.be/watch?v=AbcDef12-_3",
        "https://youtube.com/shorts/AbcDef12-_3/more",
    ] {
        let reply = client
            .call_tool(tool(
                "research_sources",
                json!({"mode":"external","sources":["youtube"],"lookup":[ID,bad]}),
            ))
            .await
            .unwrap();
        assert!(reply.is_error.unwrap_or(false), "{bad}");
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn search_uses_one_page_and_metadata_cannot_verify_video_content() {
    let today = Utc::now().date_naive();
    let (server,requests)=fixture(move |uri,headers|{
        assert_eq!(uri.path(),"/youtube.googleapis.com/youtube/v3/search");
        let params=query(&uri);
        assert_eq!(params["q"],"claimed statement");
        assert_eq!(params["part"],"snippet");
        assert_eq!(params["type"],"video");
        assert_eq!(params["order"],"date");
        assert_eq!(params["maxResults"],"10");
        assert_eq!(params["publishedAfter"],format!("{today}T00:00:00Z"));
        assert!(!params.contains_key("pageToken"));
        assert!(!headers.contains_key("authorization"));
        let snippet=json!({"publishedAt":format!("{today}T01:00:00Z"),"title":"News","description":"Claimed statement"});
        let row=json!({"id":{"kind":"youtube#video","videoId":ID},"snippet":snippet});
        axum::Json(json!({"nextPageToken":"unused","items":[row,row,
            {"id":{"kind":"youtube#channel","channelId":"abc"},"snippet":snippet},
            {"id":{"kind":"youtube#video","videoId":"bad"},"snippet":snippet}
        ]})).into_response()
    }).await;
    let client = connect(server).await;
    let out = call(
        &client,
        "verify_claim",
        json!({"query":"claimed statement","mode":"external","sources":["youtube"],"days":1}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let stats = &out["comparison"]["youtube"];
    assert_eq!(stats["articles"], 1);
    assert_eq!(stats["has_more"], true);
    assert_eq!(stats["usage"], "search_list_quota");
    assert_eq!(stats["estimated_quota_units"], 1);
    assert_eq!(out["timeline"][0]["evidence"], "provider_metadata");
    assert_eq!(out["timeline"][0]["snippet"], "Claimed statement");
    assert_eq!(out["verification"]["verdict"], "insufficient_evidence");
    assert_eq!(out["verification"]["exact_mentions"], json!([]));
}

#[tokio::test]
async fn missing_metadata_is_explicit_and_hidden_or_deleted_videos_are_suppressed() {
    let (server,requests)=fixture(|_,_|{
        axum::Json(json!({"items":[
            {"id":ID, "snippet":{"description":"No date or title"}},
            {"id":OTHER,"snippet":{"publishedAt":"2024-02-03T00:01:02Z","title":"No description"}},
            {"id":"Private1234","status":{"privacyStatus":"private"},"snippet":{"title":"private content"}},
            {"id":"Deleted1234","status":{"uploadStatus":"deleted"},"snippet":{"title":"deleted content"}},
            {"id":"Unknown1234","snippet":{"title":"unrequested content"}},
        ]})).into_response()
    }).await;
    let client = connect(server).await;
    let out=call(&client,"research_sources",json!({
        "mode":"external","sources":["youtube"],"lookup":[ID,OTHER,"Private1234","Deleted1234","Missing1234"]
    })).await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let stats = &out["comparison"]["youtube"];
    assert_eq!(stats["articles"], 1);
    assert_eq!(stats["undated_excluded"], 1);
    assert_eq!(
        stats["unavailable"],
        json!({"Private1234":"private","Deleted1234":"deleted","Missing1234":"not_found"})
    );
    assert_eq!(stats["status"], "partial");
    assert_eq!(stats["estimated_quota_units"], 1);
    let undated = &out["undated_videos"][0];
    assert_eq!(undated["details"]["id"], ID);
    assert_eq!(undated["evidence"], "provider_metadata");
    assert_eq!(undated["snippet"], "No date or title");
    assert_eq!(
        undated["details"]["missing_fields"],
        json!(["title", "published_at", "statistics"])
    );
    assert_eq!(
        out["timeline"][0]["details"]["missing_fields"],
        json!(["description", "statistics"])
    );
    for hidden in ["private content", "deleted content", "unrequested content"] {
        assert!(!out.to_string().contains(hidden));
    }
}

fn video_with_captions(key: &str) -> Option<String> {
    if key == "XYZ_YOUTUBE_OAUTH_TOKEN" {
        Some("synthetic-captions-secret".into())
    } else {
        approved(key)
    }
}

#[tokio::test]
async fn captions_require_separate_approval_even_for_agents_with_metadata_access() {
    let (base, requests) = fixture(|_, _| StatusCode::BAD_REQUEST.into_response()).await;
    for (blocked, reason) in [
        ("XYZ_ALLOW_YOUTUBE_CAPTIONS", "approval_required"),
        ("XYZ_YOUTUBE_OAUTH_TOKEN", "missing_credentials"),
        ("XYZ_ALLOW_YOUTUBE", "approval_required"),
        ("agent", "access_denied"),
    ] {
        let mut server = base.clone();
        server.providers = Providers::read(|key| {
            if key == blocked {
                None
            } else {
                video_with_captions(key)
            }
        });
        server.providers.origin = base.providers.origin.clone();
        if blocked == "agent" {
            server.providers.restrict(&[Provider::Youtube], false);
        }
        let client = connect(server).await;
        let capabilities = call(&client, "get_capabilities", json!({})).await;
        let youtube = &capabilities["providers"]["youtube"];
        assert_eq!(youtube["available"], blocked != "XYZ_ALLOW_YOUTUBE");
        assert_eq!(youtube["lookup_limit"], 10);
        assert_eq!(youtube["captions"]["available"], false);
        assert_eq!(youtube["captions"]["reason"], reason);
        let report = call(
            &client,
            "research_sources",
            json!({
                "mode":"external","sources":["youtube"],"lookup":[ID],"caption_language":"ja"
            }),
        )
        .await;
        assert_eq!(report["comparison"]["youtube"]["warning"], reason);
        assert_eq!(report["comparison"]["youtube"]["requests"], 0);
        assert!(!capabilities.to_string().contains("synthetic-"));
        assert!(!report.to_string().contains("synthetic-"));
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn timestamps_from_a_full_description_are_linked_only_for_ordered_chapters() {
    let (server, requests) = fixture(|_, _| {
        let mut sample = video(ID);
        sample["snippet"]["description"] =
            json!("Overview\n00:00 Introduction\n01:02 Examples\n1:02:03 Wrap-up");
        let mut invalid = video(OTHER);
        invalid["snippet"]["description"] = json!("00:00 Not chapters\n00:01 Rapid\n01:00 Short");
        axum::Json(json!({"items":[sample,invalid]})).into_response()
    })
    .await;
    let client = connect(server).await;
    let out = call(
        &client,
        "research_sources",
        json!({"mode":"external","sources":["youtube"],"lookup":[ID,OTHER]}),
    )
    .await;
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let chapters = out["timeline"][0]["details"]["chapters"]
        .as_array()
        .unwrap();
    assert_eq!(chapters.len(), 3);
    assert_eq!(chapters[0]["start_seconds"], 0);
    assert_eq!(chapters[1]["title"], "Examples");
    assert_eq!(
        chapters[1]["url"],
        format!("https://www.youtube.com/watch?v={ID}&t=62s")
    );
    assert_eq!(chapters[2]["start_seconds"], 3723);
    assert!(out["timeline"][1]["details"].get("chapters").is_none());
}

#[tokio::test]
async fn captions_require_one_video_and_a_language_tag() {
    let (mut server, requests) = fixture(|_, _| StatusCode::BAD_REQUEST.into_response()).await;
    let origin = server.providers.origin.take();
    server.providers = Providers::read(video_with_captions);
    server.providers.origin = origin;
    let client = connect(server).await;
    for (lookup, lang, source) in [
        (vec![], "ja", "youtube"),
        (vec![ID, OTHER], "ja", "youtube"),
        (vec![ID], "", "youtube"),
        (vec![ID], "en/US", "youtube"),
        (vec![ID], "en--US", "youtube"),
        (vec!["123"], "en", "x"),
    ] {
        let reply = client
            .call_tool(tool(
                "research_sources",
                json!({
                    "mode":"external","sources":[source],"lookup":lookup,"caption_language":lang
                }),
            ))
            .await
            .unwrap();
        assert!(
            reply.is_error.unwrap_or(false),
            "{source} {lookup:?} {lang}"
        );
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

fn track(id: &str, language: &str) -> Value {
    json!({"id":id,"kind":"youtube#caption","snippet":{
        "videoId":ID,"language":language,"isDraft":false,"status":"serving","trackKind":"standard"
    }})
}

async fn caption_fixture(
    handler: impl Fn(Uri, HeaderMap) -> Response + Send + Sync + 'static,
) -> (McpServer, Arc<AtomicUsize>) {
    let (mut server, requests) = fixture(handler).await;
    let origin = server.providers.origin.take();
    server.providers = Providers::read(video_with_captions);
    server.providers.origin = origin;
    server.direct = false;
    (server, requests)
}

#[tokio::test]
async fn one_authorized_caption_track_is_linked_to_the_video_and_cites_exact_mentions() {
    let (server,requests)=caption_fixture(|uri,headers|{
        assert!(!uri.to_string().contains("synthetic-"));
        let params=query(&uri);
        if uri.path()=="/youtube.googleapis.com/youtube/v3/videos" {
            assert_eq!(headers["x-goog-api-key"],"synthetic-youtube-secret");
            assert!(!headers.contains_key("authorization"));
            assert_eq!(params["id"],ID);
            return axum::Json(json!({"items":[video(ID)]})).into_response()
        }
        assert!(!headers.contains_key("x-goog-api-key"));
        assert_eq!(headers["authorization"],"Bearer synthetic-captions-secret");
        match uri.path() {
            "/youtube.googleapis.com/youtube/v3/captions" => {
                assert_eq!(params["part"],"snippet");
                assert_eq!(params["videoId"],ID);
                let mut hidden=track("draft","ja");
                hidden["snippet"]["isDraft"]=json!(true);
                let mut wrong=track("wrong","ja");
                wrong["snippet"]["videoId"]=json!(OTHER);
                let mut automatic=track("auto","ja");
                automatic["snippet"]["trackKind"]=json!("ASR");
                axum::Json(json!({"items":[track("eng","en"),hidden,wrong,automatic,track("caption-B_1","ja")]})).into_response()
            }
            "/youtube.googleapis.com/youtube/v3/captions/caption-B_1" => {
                assert_eq!(params["tfmt"],"srt");
                assert!(!params.contains_key("tlang"));
                ([("content-type","application/octet-stream")],"\u{feff}1\r\n00:00:12,345 --> 00:00:15,000\r\n引用された\r\n発言\r\n\r\n2\r\n01:00:02,000 --> 01:00:04,125\r\n第二の発言\r\n").into_response()
            }
            _=>panic!("unexpected route")
        }
    }).await;
    let observer = server.clone();
    let client = connect(server).await;
    let caps = call(&client, "get_capabilities", json!({})).await;
    assert_eq!(caps["providers"]["youtube"]["captions"]["available"], true);
    let out=call(&client,"verify_claim",json!({
        "mode":"external","sources":["youtube"],"lookup":[ID,URLS[1]],"caption_language":"JA","query":"引用された"
    })).await;
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    let stats = &out["comparison"]["youtube"];
    assert_eq!(stats["requests"], 3);
    assert_eq!(stats["pages"], 1);
    assert_eq!(stats["estimated_quota_units"], 251);
    assert_eq!(stats["status"], "ok");
    let captions = &out["timeline"][0]["details"]["captions"];
    assert_eq!(captions["language"], "ja");
    assert_eq!(captions["track_kind"], "standard");
    assert_eq!(captions["has_more"], false);
    let cues = captions["cues"].as_array().unwrap();
    assert_eq!(cues.len(), 2);
    assert_eq!(cues[0]["start_ms"], 12345);
    assert_eq!(cues[0]["end_ms"], 15000);
    assert_eq!(cues[0]["text"], "引用された\n発言");
    assert_eq!(cues[1]["start_ms"], 3602000);
    let url = format!("https://www.youtube.com/watch?v={ID}&t=12s");
    assert_eq!(cues[0]["url"], url);
    assert_eq!(out["verification"]["exact_mentions"], json!([url]));
    assert!(!observer.can_fetch(&url));
    assert!(!out.to_string().contains("synthetic-"));
}

#[tokio::test]
async fn missing_captions_denied_downloads_and_deleted_videos_remain_distinct() {
    for (case, reason, calls, units) in [
        ("empty", "no_captions", 2, 51),
        ("language", "caption_language_unavailable", 2, 51),
        ("denied", "access_denied", 3, 251),
        ("quota", "quota_exceeded", 2, 51),
        ("missing", "not_found", 1, 1),
        ("private", "private", 1, 1),
        ("deleted", "deleted", 1, 1),
        ("invalid", "invalid_response", 2, 51),
        ("bad_visibility", "invalid_response", 2, 51),
        ("malformed", "invalid_response", 3, 251),
    ] {
        let (server, requests) = caption_fixture(move |uri, _| match uri.path() {
            "/youtube.googleapis.com/youtube/v3/videos" => {
                let mut row = video(ID);
                if case == "private" {
                    row["status"]["privacyStatus"] = json!("private");
                }
                if case == "deleted" {
                    row["status"]["uploadStatus"] = json!("deleted");
                }
                let rows = if case == "missing" { vec![] } else { vec![row] };
                axum::Json(json!({"items":rows})).into_response()
            }
            "/youtube.googleapis.com/youtube/v3/captions" => {
                let rows = match case {
                    "quota" => {
                        return (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({"error":{"errors":[{"reason":"quotaExceeded"}]}})),
                        )
                            .into_response();
                    }
                    "empty" => vec![],
                    "language" => vec![track("english", "en")],
                    "invalid" => vec![track("../wrong", "ja")],
                    "bad_visibility" => {
                        let mut track = track("sample", "ja");
                        track["snippet"]["isDraft"] = json!("true");
                        vec![track]
                    }
                    _ => vec![track("sample", "ja")],
                };
                axum::Json(json!({"items":rows})).into_response()
            }
            "/youtube.googleapis.com/youtube/v3/captions/sample" if case == "denied" => {
                (StatusCode::FORBIDDEN, "synthetic-captions-secret").into_response()
            }
            "/youtube.googleapis.com/youtube/v3/captions/sample" if case == "malformed" => {
                "1\n00:00:01,333 --> 00:00:00,200\ninvalid\n".into_response()
            }
            _ => StatusCode::BAD_REQUEST.into_response(),
        })
        .await;
        let client = connect(server).await;
        let out = call(
            &client,
            "research_sources",
            json!({
                "mode":"external","sources":["youtube"],"lookup":[ID],"caption_language":"ja"
            }),
        )
        .await;
        let stats = &out["comparison"]["youtube"];
        assert_eq!(requests.load(Ordering::SeqCst), calls, "{case}");
        assert_eq!(stats["warning"], reason, "{case}");
        assert_eq!(stats["estimated_quota_units"], units, "{case}");
        if calls == 1 {
            assert_eq!(stats["status"], "error", "{case}");
            assert!(out["timeline"].as_array().unwrap().is_empty());
        } else {
            assert_eq!(stats["status"], "partial", "{case}");
            assert_eq!(out["timeline"][0]["details"]["id"], ID);
            assert!(out["timeline"][0]["details"].get("captions").is_none());
        }
        assert!(!out.to_string().contains("synthetic-"));
    }
}

#[tokio::test]
async fn long_captions_stop_at_the_declared_limit_with_no_extra_requests() {
    let (server, requests) = caption_fixture(|uri, _| match uri.path() {
        "/youtube.googleapis.com/youtube/v3/videos" => {
            axum::Json(json!({"items":[video(ID)]})).into_response()
        }
        "/youtube.googleapis.com/youtube/v3/captions" => {
            axum::Json(json!({"items":[track("sample","en-US")]})).into_response()
        }
        "/youtube.googleapis.com/youtube/v3/captions/sample" => (1..=21)
            .map(|n| {
                format!(
                    "{n}\n00:00:{n:02},000 --> 00:00:{n:02},999\n{}\n\n",
                    "字".repeat(501)
                )
            })
            .collect::<String>()
            .into_response(),
        _ => panic!("unexpected route"),
    })
    .await;
    let client = connect(server).await;
    let caps = call(&client, "get_capabilities", json!({})).await;
    let out = call(
        &client,
        "research_sources",
        json!({
            "mode":"external","sources":["youtube"],"lookup":[ID],"caption_language":"en-US"
        }),
    )
    .await;
    let captions = &out["timeline"][0]["details"]["captions"];
    assert_eq!(captions["has_more"], true);
    let cues = captions["cues"].as_array().unwrap();
    assert_eq!(cues.len(), 20);
    assert_eq!(
        caps["providers"]["youtube"]["captions"]["cue_limit"],
        cues.len()
    );
    assert_eq!(cues[0]["truncated"], true);
    assert_eq!(cues[0]["text"].as_str().unwrap().chars().count(), 500);
    assert_eq!(requests.load(Ordering::SeqCst), 3);
}
