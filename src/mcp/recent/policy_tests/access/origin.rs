// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use axum::response::Html;

pub(super) struct Site {
    pub searcher: Searcher,
    pub hits: Arc<Mutex<Vec<String>>>,
    pub base: String,
    pub api: String,
    _root: tempfile::TempDir,
}

impl Site {
    pub async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let index = root.path().join("index");
        let mut links = Vec::new();
        let db = LocalIndex::open_for_write(&index).unwrap();
        for service in SERVICES {
            let home = format!("https://{}/", service.domain);
            for url in [service.url, service.other, &home] {
                let title = format!("Sample entry {}", links.len());
                db.add(&Page {
                    url,
                    title: &title,
                    body: "sample",
                    snippet: "",
                    lang: "en",
                })
                .unwrap();
                links.push(
                    json!({"url":url,"title":[{"value":title}],"extract":[{"value":"snippet"}]}),
                );
            }
        }
        db.commit().unwrap();
        drop(db);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let seen = hits.clone();
        let app = Router::new().fallback(get(move |uri: Uri, headers: HeaderMap| {
            seen.lock().unwrap().push(uri.path().to_owned());
            let links = links.clone();
            async move { response(uri, headers, links) }
        }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = format!("http://{address}");
        let base = format!("http://docs.example:{}", address.port());
        let mut engine = EngineConfig::new("mwmbl", "mwmbl", "mwm", &["general"]);
        engine.base_url = Some(format!("{api}/api/v1"));
        let mut settings = Settings::defaults();
        settings.engines = vec![engine];
        settings.search.local_index_path = index.display().to_string();
        settings.search.wikipedia_index_path.clear();
        settings.search.embedding_url.clear();
        settings.search.site_scoped_retry = false;
        settings.outgoing.retries = 0;
        settings.outgoing.host_spacing_overrides.clear();
        let mut searcher = Searcher::new(settings).unwrap();
        searcher.page_reader = crate::fetch::PageReader::new(
            &searcher.settings.outgoing,
            &[
                "docs.example",
                "x.com",
                "www.reddit.com",
                "reddit.com",
                "www.youtube.com",
                "youtube.com",
            ]
            .map(|host| (host.into(), address)),
        )
        .unwrap();
        Site {
            searcher,
            hits,
            base,
            api,
            _root: root,
        }
    }
}

fn response(uri: Uri, headers: HeaderMap, links: Vec<Value>) -> Response {
    assert!(!uri.to_string().contains("synthetic-"));
    let path = uri.path();
    let now = format!("{}T00:00:00Z", Utc::now().date_naive());
    let params = query(&uri);
    for service in SERVICES {
        if path != service.lookup && path != service.search {
            continue;
        }
        let lookup = path == service.lookup;
        let id = service.id;
        let payload = match service.key {
            "x" => {
                assert!(
                    headers["authorization"] == "Bearer synthetic-x-secret",
                    "invalid authorization"
                );
                if !lookup {
                    if params["query"] == "busy" {
                        return (StatusCode::TOO_MANY_REQUESTS, "denied-canary").into_response();
                    }
                    assert!(params["query"] == "sample");
                }
                let data =
                    json!({"id":id,"text":"A sample post","created_at":now,"author_id":"100"});
                json!({"data":if lookup { data } else { json!([data]) },
                       "includes":{"users":[{"id":"100","name":"Sample","username":"sample"}]}})
            }
            "reddit" => {
                assert!(
                    headers["authorization"] == "Bearer synthetic-reddit-secret",
                    "invalid authorization"
                );
                assert!(headers["user-agent"] == TEST_AGENT);
                if lookup {
                    assert!(params["id"] == "t3_ab123");
                } else {
                    if params["q"] == "revoked" {
                        return (StatusCode::UNAUTHORIZED, "denied-canary").into_response();
                    }
                    assert!(params["q"] == "sample");
                }
                json!({"kind":"Listing","data":{"children":[{"kind":"t3","data":{
                    "id":id,"name":"t3_ab123","subreddit":"sample","title":"Sample post",
                    "is_self":true,"selftext":"Sample body","created_utc":Utc::now().timestamp(),
                    "permalink":"/r/sample/comments/ab123/sample/"}}],"after":null}})
            }
            "youtube" => {
                assert!(
                    headers["x-goog-api-key"] == "synthetic-youtube-secret",
                    "invalid key"
                );
                assert!(!headers.contains_key("authorization"));
                let id = if lookup {
                    if params["id"] == "Deleted1234" {
                        return axum::Json(json!({"items":[{"id":"Deleted1234",
                            "snippet":{"title":"denied-canary"},"status":{"uploadStatus":"deleted"}}]})).into_response();
                    }
                    assert!(params["id"] == id);
                    json!(id)
                } else {
                    assert!(params["q"] == "sample");
                    json!({"kind":"youtube#video","videoId":id})
                };
                json!({"items":[{"id":id,"snippet":{"title":"Sample video","description":"Sample metadata","publishedAt":now},
                    "status":{"privacyStatus":"public","uploadStatus":"processed"}}]})
            }
            _ => unreachable!(),
        };
        return axum::Json(payload).into_response();
    }
    assert!(!headers.contains_key("authorization") && !headers.contains_key("x-goog-api-key"));
    for service in SERVICES {
        if path == format!("/exports/{}.json", service.key) {
            return axum::Json(
                json!({"id":service.id,"origin":service.url,"text":"sample export"}),
            )
            .into_response();
        }
    }
    match path {
        "/api/v1/search/" => axum::Json(links).into_response(),
        "/robots.txt" => "User-agent: *\nDisallow: /blocked\n".into_response(),
        "/html" => Html("<article>htmlfixture</article>").into_response(),
        "/noindex" => Html("<meta name=robots content=noindex><article>transientfixture</article>").into_response(),
        "/nofollow" => Html("<meta name=robots content=nofollow><link rel=alternate type=text/markdown href=/never><article>nofollowfixture <a href=/never>link</a></article>").into_response(),
        "/nosnippet" => ([("x-robots-tag","nosnippet")],Html("<article>snippetfixture</article>")).into_response(),
        "/challenge" => Html("<title>Just a moment...</title><p>Verify you are human. denied-canary</p>").into_response(),
        "/login" => (StatusCode::UNAUTHORIZED,"denied-canary").into_response(),
        "/forbidden" => (StatusCode::FORBIDDEN,"denied-canary").into_response(),
        "/busy" => (StatusCode::TOO_MANY_REQUESTS,"denied-canary").into_response(),
        "/deleted" => (StatusCode::GONE,"denied-canary").into_response(),
        "/js" => Html("<article>Loading</article><script>document.querySelector('article').textContent = 'renderedfixture'</script>").into_response(),
        "/js-private" => Html(r#"<article>Loading</article><script>
            const tag = document.createElement('meta')
            tag.name = 'robots'
            tag.content = 'noindex'
            document.head.appendChild(tag)
            document.querySelector('article').textContent = 'transientfixture'
            </script>"#).into_response(),
        "/js-check" => Html(r#"<main>Loading</main><script>
            document.title = 'Just a moment...'
            document.querySelector('main').textContent = 'Verify you are human. denied-canary'
            </script>"#).into_response(),
        _ => panic!("unplanned request"),
    }
}
