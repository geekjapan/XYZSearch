// SPDX-License-Identifier: AGPL-3.0-or-later
//! Real HTTP tool permissions, a pinned mock origin and real v4 indexes.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    response::{Html, IntoResponse, Redirect},
    routing::get,
};
use http_body_util::BodyExt;
use rustxng::{
    aggregator::Searcher,
    fetch::PageReader,
    localindex::{LocalIndex, Page},
    settings::{AgentAccess, Settings},
    web::{AppState, router},
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use tower::ServiceExt;

struct Site {
    app: Router,
    base: String,
    hits: Arc<Mutex<Vec<String>>>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    withdrawn: Arc<AtomicBool>,
    converged: Arc<AtomicBool>,
}

impl Site {
    async fn fixture(root: &Path) -> Self {
        let hits = Arc::new(Mutex::new(Vec::new()));
        let log = hits.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let base = format!("http://example.com:{}", address.port());
        let robots = format!("User-agent: *\nAllow: /\nSitemap: {base}/sitemap.xml\n");
        let sitemap = format!(
            "<urlset><url><loc>{base}/article</loc></url><url><loc>{base}/other</loc></url></urlset>"
        );
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let withdrawn = Arc::new(AtomicBool::new(false));
        let (notify, wait, removed) = (entered.clone(), release.clone(), withdrawn.clone());
        let converged = Arc::new(AtomicBool::new(false));
        let (duplicate, alias) = (converged.clone(), converged.clone());
        const PRIMARY: &str = "<article>Rust currentmarker primary reference</article>";
        let server = Router::new()
            .route("/a",get(||async { Html(PRIMARY) }))
            .route("/b",get(move||{
                let same=duplicate.load(Ordering::SeqCst);
                async move {Html(if same {PRIMARY} else {"<article>Rust stalemarker old version</article>"})}
            }))
            .route("/alias",get(move||{
                let redirect=alias.load(Ordering::SeqCst);
                async move {
                    if redirect {Redirect::temporary("/a").into_response()}
                    else {Html("<article>Rust oldaliasmarker alternate source</article>").into_response()}
                }
            }))
            .route("/robots.txt", get(|| async { robots }))
            .route("/sitemap.xml",get(|| async { ([(header::CONTENT_TYPE, "application/xml")], sitemap) }))
            .route("/feed",get(||async { ([(header::CONTENT_TYPE,"application/rss+xml")],"<rss><channel><item><title>Rust</title><link>/feed-target</link></item><item><title>Rust</title><link>/article#again</link></item></channel></rss>") }))
            .route("/seed",get(||async { Html(r#"<link rel="alternate" type="application/rss+xml" href="/feed">
                <article>Rust collection <a href="/article">Overview</a>
                <a href="http://blocked.example/excluded">Rust excluded</a>
                <a href="http://another.example/useful">Rust related</a>
                <a rel="nofollow" href="/ignored">Rust ignored</a></article>"#) }))
            .route("/visibility", get(|| async { Html(r#"<main>Rust collection
                <a hidden href="http://extras.example/hidden">Rust</a>
                <a href="http://extras.example/masked">Site <span hidden>Rust</span></a>
                <a href="http://extras.example/visible"><b>Rust</b> guide</a>
                </main>"#) }))
            .route("/visible", get(|| async { Html("<article>Rust guide about borrowing</article>") }))
            .route("/article",get(move||{
                let remove=removed.load(Ordering::SeqCst);
                async move { if remove {Html("<meta name='robots' content='noindex'><article>Rust withdrawncanary</article>")}
                   else {Html("<title>Rust</title><article>Rust isolationmarker unique to this theme</article>")} }
            }))
            .route("/slow",get(move|| {
                let (notify,wait)=(notify.clone(),wait.clone());
                async move {notify.notify_one();wait.notified().await;Html("<article>Rust rejectedmarker</article>")}
            }))
            .route("/second",get(||async { Html("<article>Other subject with secondarymarker</article>") }))
            .route("/other",get(||async { Html("<article>Rust extramarker</article>") }))
            .route("/fail",get(||async { StatusCode::SERVICE_UNAVAILABLE }))
            .layer(axum::middleware::from_fn(move |request: Request<Body>, next: axum::middleware::Next| {
                if request.uri().path()!="/robots.txt" { log.lock().unwrap().push(request.uri().path().to_owned()); }
                async move { next.run(request).await }
            }));
        tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let index = root.join("shared");
        LocalIndex::open_for_write(&index)
            .unwrap()
            .upsert_page(&Page {
                url: &format!("{base}/local"),
                title: "Rust collection",
                body: "Rust indexed locally",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        let mut settings = Settings::defaults();
        settings.engines.clear();
        settings.search.local_index_path = index.display().to_string();
        settings.search.wikipedia_index_path.clear();
        settings.server.secret_key = "fixture".into();
        settings.mcp.auth_token = "operator".into();
        for (name, fetch, index) in [
            ("writer", true, true),
            ("reader", true, false),
            ("local", false, true),
        ] {
            let tools = [
                "search",
                "crawl_site",
                "search_theme",
                "semantic_search",
                "map_site",
                "crawl_theme",
                "get_job_results",
                "get_job_status",
                "cancel_job",
                "resume_job",
                "list_jobs",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect();
            settings.mcp.agents.push(AgentAccess {
                name: name.into(),
                token: name.into(),
                tools,
                fetch,
                index,
                ..Default::default()
            });
        }
        settings.mcp.agents.push(AgentAccess {
            name: "narrow".into(),
            token: "narrow".into(),
            tools: vec!["map_site".into()],
            fetch: true,
            index: true,
            ..Default::default()
        });
        let mut searcher = Searcher::new(settings).unwrap();
        searcher.page_reader = PageReader::new(
            &searcher.settings.outgoing,
            &[
                ("example.com".into(), address),
                ("extras.example".into(), address),
            ],
        )
        .unwrap();
        std::fs::write(
            root.join("scope.json"),
            json!({"theme":"other","agents":["writer"],"urls":[format!("{base}/local")]})
                .to_string(),
        )
        .unwrap();
        Self {
            app: router(AppState::new(searcher)),
            base,
            hits,
            entered,
            release,
            withdrawn,
            converged,
        }
    }

    async fn post(&self, user: &str, name: &str, args: Value) -> Result<Value, String> {
        let uri = if name == "themes" {
            "/api/v1/themes".to_owned()
        } else {
            format!("/api/v1/tools/{name}")
        };
        let request = Request::post(uri)
            .header(header::AUTHORIZATION, format!("Bearer {user}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(args.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        if !status.is_success() {
            return Err(format!("{status} {}", String::from_utf8_lossy(&bytes)));
        }
        Ok(serde_json::from_slice(&bytes).unwrap())
    }

    async fn tool(&self, user: &str, name: &str, args: Value) -> Value {
        self.post(user, name, args)
            .await
            .unwrap_or_else(|e| panic!("{user} {name}: {e}"))
    }

    async fn wait(&self, user: &str, id: &Value) -> Value {
        let start = Instant::now();
        loop {
            let status = self
                .tool(user, "get_job_status", json!({"job_id":id}))
                .await;
            if !matches!(status["status"].as_str(), Some("running" | "queued")) {
                return status;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{status}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn first_page(&self, id: &Value) -> Value {
        let start = Instant::now();
        loop {
            let state = self
                .tool("writer", "get_job_status", json!({"job_id":id}))
                .await;
            if state["processed"] == 1 {
                return state;
            }
            assert!(start.elapsed() < Duration::from_secs(8), "{state}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn find(&self, user: &str, name: &str, query: &str) -> Value {
        self.tool(user, "search_theme", json!({"name":name,"query":query}))
            .await
    }

    fn theme(&self, name: &str) -> Value {
        let (seed, word) = if name == "rust" {
            ("seed", "rust")
        } else {
            ("second", "other")
        };
        json!({"name":name, "seeds":[format!("{}/{seed}",self.base)], "keywords":[word],
            "include_feeds":true,"include_sitemaps":true,"exclude":["blocked.example"],
            "max_pages":5,"max_depth":1,"per_host":5,
            "access":{"readers":["reader"],"managers":["writer","local","narrow"],"origins":[]}})
    }

    async fn save(&self, theme: Value) -> Value {
        self.tool("operator", "themes", json!({"action":"save","theme":theme}))
            .await
    }
}

#[test]
fn scoped_themes() {
    for write in ["1", "0"] {
        let root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .env("XYZ_ALLOW_FETCH", "1")
            .env("XYZ_ALLOW_INDEX", write)
            .env("XYZ_TOOLS", "full")
            .env("XYZ_JOB_DIR", root.path())
            .env_remove("XYZ_WEBHOOK_URL")
            .env_remove("XYZ_QDRANT_URL")
            .env("XYZ_VECTOR_SCOPE", root.path().join("scope.json"))
            .env_remove("XYZ_VECTOR_GENERATION")
            .args(["--ignored", "--exact", "scoped_worker", "--nocapture"])
            .output()
            .unwrap();
        print!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[tokio::test]
#[ignore = "invoked by scoped_themes with private job dir and permissions"]
async fn scoped_worker() {
    let root = std::path::PathBuf::from(std::env::var_os("XYZ_JOB_DIR").unwrap());
    let site = Site::fixture(&root).await;
    let mut rust = site.theme("rust");
    rust["max_depth"] = json!(0);
    let mut other = site.theme("other");
    other["access"]["managers"] = json!([]);
    other["max_depth"] = json!(0);
    assert_eq!(site.save(rust.clone()).await["access"], rust["access"]);
    site.save(other).await;
    check_permissions(&site, &rust).await;
    let selected = discover(&site, &root).await;
    if std::env::var("XYZ_ALLOW_INDEX").as_deref() != Ok("1") {
        published_search_with_writes_disabled(&site, &root, selected).await;
        return;
    }
    let initial = publish_and_search(&site, &root, selected).await;
    let partial = interrupt_and_resume(&site, &initial).await;
    reject_damaged_checkpoint(&site, &root, &partial).await;
    revoke_during_fetch(&site, &root, &rust, &initial["job_id"], &partial).await;
    withdraw_and_restrict(&site, &root, rust, &partial).await;
    recrawl_converged_sources(&site).await;
    check_visible_theme_requests(&site).await;
}

async fn published_search_with_writes_disabled(site: &Site, root: &Path, selected: Value) {
    // A v4 snapshot provided by an operator before starting a read-only server.
    let id = "1".repeat(32);
    let theme = root.join("themes/rust");
    let generation = theme.join("generations").join(&id);
    let url = format!("{}/published", site.base);
    LocalIndex::open_for_write(&generation)
        .unwrap()
        .upsert_page(&Page {
            url: &url,
            title: "Rust",
            body: "publishedmarker",
            lang: "en",
            snippet: "",
        })
        .unwrap();
    let verified = LocalIndex::verify_dir(&generation).unwrap();
    assert!(verified.ok && verified.checksum_ok);
    let pointer = theme.join("current.json");
    std::fs::write(&pointer, serde_json::to_vec(&id).unwrap()).unwrap();
    let before = std::fs::read(generation.join("meta.json")).unwrap();
    assert!(site.post("writer", "crawl_theme", selected).await.is_err());
    let hits = site.find("reader", "rust", "publishedmarker").await;
    assert_eq!(hits["results"][0]["url"], url);
    assert_eq!(hits["generation"], id);
    assert_eq!(std::fs::read(generation.join("meta.json")).unwrap(), before);
    assert_eq!(site.hits.lock().unwrap().len(), 0);
}

async fn reject_damaged_checkpoint(site: &Site, root: &Path, previous: &Value) {
    let args = json!({"name":"rust","urls":[format!("{}/article",site.base),format!("{}/fail",site.base)]});
    let job = site.tool("writer", "crawl_theme", args).await;
    let id = &job["job_id"];
    site.first_page(id).await;
    let args = json!({"job_id":id});
    site.tool("writer", "cancel_job", args.clone()).await;
    assert_eq!(site.wait("writer", id).await["status"], "cancelled");
    // Simulate a restored page file from a different checkpoint. Even though
    // one page was processed, the mismatched cursor cannot change the index.
    let file = root.join(id.as_str().unwrap()).join("0");
    let mut page: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    page["url"] = json!(format!("{}/wrong-page", site.base));
    std::fs::write(file, serde_json::to_vec(&page).unwrap()).unwrap();
    site.tool("writer", "resume_job", args).await;
    let failed = site.wait("writer", id).await;
    assert_eq!(failed["status"], "failed", "{failed}");
    assert_eq!(failed["indexed"], 0);
    assert!(failed["message"].as_str().unwrap().contains("checkpoint"));
    let hits = site.find("reader", "rust", "isolationmarker").await;
    assert_eq!(hits["generation"], previous["generation"]);
    assert_eq!(hits["results"][0]["url"], format!("{}/article", site.base));
}

async fn check_permissions(site: &Site, rust: &Value) {
    assert!(
        site.post(
            "narrow",
            "map_site",
            json!({"theme":"rust","search_results":true})
        )
        .await
        .is_err()
    );
    assert!(
        site.post("reader", "themes", json!({"action":"save","theme":rust}))
            .await
            .is_err()
    );
    let mut downgraded = rust.clone();
    downgraded.as_object_mut().unwrap().remove("access");
    assert!(
        site.post(
            "operator",
            "themes",
            json!({"action":"save","theme":downgraded})
        )
        .await
        .is_err()
    );
    for (agent, theme) in [
        ("writer", "other"),
        ("reader", "rust"),
        ("local", "rust"),
        ("narrow", "rust"),
    ] {
        assert!(
            site.post(agent, "crawl_theme", json!({"name":theme}))
                .await
                .is_err()
        );
    }
    assert!(
        site.post("writer", "map_site", json!({"theme":"other"}))
            .await
            .is_err()
    );
    assert!(
        site.post(
            "writer",
            "search_theme",
            json!({"name":"other","query":"other"})
        )
        .await
        .is_err()
    );
    assert_eq!(site.hits.lock().unwrap().len(), 0);
    for args in [
        json!({"theme":"other","query":"Rust","mode":"local","keywords_only":true}),
        json!({"query":"Rust","mode":"local","keywords_only":true}),
    ] {
        assert!(
            site.post("writer", "semantic_search", args).await.is_err(),
            "a private theme must not use shared keyword fallback"
        );
    }
    for urls in [
        vec!["http://blocked.example/excluded".into()],
        vec!["https://example.com/bad".into()],
        (0..6)
            .map(|i| format!("{}/excess/{i}", site.base))
            .collect(),
    ] {
        assert!(
            site.post("writer", "crawl_theme", json!({"name":"rust","urls":urls}))
                .await
                .is_err()
        );
    }
}

async fn discover(site: &Site, root: &Path) -> Value {
    let started = Instant::now();
    let args = json!({"theme":"rust","search_results":true,"max_fetches":3});
    let local = site.tool("local", "map_site", args.clone()).await;
    assert_eq!(local["data"][0]["fetches"], 0);
    assert!(local.to_string().contains("/local"), "{local}");
    assert!(site.hits.lock().unwrap().is_empty());
    let raw = site.tool("reader", "map_site", args.clone()).await;
    let report = &raw["data"][0];
    let candidates = report["candidates"].as_array().unwrap();
    let get = |suffix: &str| {
        candidates
            .iter()
            .find(|c| c["url"].as_str().unwrap().ends_with(suffix))
            .unwrap_or_else(|| panic!("{suffix}: {raw}"))
    };
    assert_eq!(report["fetches"], 3, "{raw}");
    assert_eq!(get("/seed")["source"], "seed");
    assert_eq!(get("/article")["source"], "link");
    assert_eq!(get("/feed-target")["source"], "feed");
    assert_eq!(get("/other")["source"], "sitemap");
    assert_eq!(get("/local")["source"], "search");
    assert_eq!(get("/excluded")["excluded"], "excluded_host");
    assert_eq!(get("/useful")["excluded"], "outside_origins");
    assert!(!raw.to_string().contains("/ignored"));
    assert!(
        candidates
            .iter()
            .all(|c| c["reason"].is_string() && c["from"].is_string())
    );
    assert_eq!(report["duplicates"], 2);
    println!(
        "proposal {} observed {} unique {} duplicates {} ms",
        report["observed"],
        candidates.len(),
        report["duplicates"],
        started.elapsed().as_millis()
    );
    assert_eq!(site.hits.lock().unwrap().len(), 3);
    let urlmap=site.tool(
              "reader","map_site",
              json!({"url":format!("{}/seed",site.base),"propose":true,"keywords":["Rust"],"max_fetches":1})
            ).await;
    assert_eq!(urlmap["data"][0]["fetches"], 1);
    assert!(urlmap.to_string().contains("another.example/useful"));
    assert!(
        site.post(
            "reader",
            "map_site",
            json!({"theme":"rust","max_fetches":11})
        )
        .await
        .is_err()
    );
    assert!(!root.join("themes/rust/current.json").exists());
    assert_eq!(
        site.find("reader", "rust", "isolationmarker").await["results"],
        json!([])
    );
    assert!(
        !LocalIndex::open(&root.join("shared"))
            .unwrap()
            .has_url(&format!("{}/article", site.base))
    );
    let selected = json!({"name":"rust","urls":[get("/article")["url"],format!("{}/article#again",site.base)]});
    site.hits.lock().unwrap().clear();
    selected
}

async fn publish_and_search(site: &Site, root: &Path, selected: Value) -> Value {
    let started = Instant::now();
    let started_job = site.tool("writer", "crawl_theme", selected).await;
    let id = &started_job["job_id"];
    let status = site.wait("writer", id).await;
    assert_eq!(status["status"], "completed", "{status}");
    assert_eq!(status["indexed"], 1, "{status}");
    assert_eq!(status["processed"], 1, "{status}");
    assert!(status["generation"].is_string(), "{status}");
    let results = site.find("reader", "rust", "isolationmarker").await;
    assert_eq!(
        results["results"][0]["url"],
        format!("{}/article", site.base)
    );
    assert_eq!(results["generation"], status["generation"]);
    println!("submit to search {} ms", started.elapsed().as_millis());
    assert_eq!(site.hits.lock().unwrap().as_slice(), ["/article"]);
    assert!(
        !LocalIndex::open(&root.join("shared"))
            .unwrap()
            .has_url(&format!("{}/article", site.base))
    );
    let args = json!({"job_id":id});
    assert!(
        site.post("reader", "get_job_results", args.clone())
            .await
            .is_err()
    );
    assert!(
        site.tool("writer", "get_job_results", args).await["page"]["markdown"]
            .as_str()
            .unwrap()
            .contains("isolationmarker")
    );
    let other = site
        .tool(
            "operator",
            "crawl_theme",
            json!({"name":"other","urls":[format!("{}/second",site.base)]}),
        )
        .await;
    assert_eq!(site.wait("operator", &other["job_id"]).await["indexed"], 1);
    assert_eq!(
        site.find("reader", "other", "secondarymarker").await["results"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        site.find("reader", "other", "isolationmarker").await["results"],
        json!([])
    );
    assert_eq!(
        site.find("reader", "rust", "secondarymarker").await["results"],
        json!([])
    );
    status
}

async fn interrupt_and_resume(site: &Site, status: &Value) -> Value {
    // Queue one update twice. The scheduler's operator identity may not take
    // the running agent's lock or learn its job id.
    let start =
        json!({"name":"rust","urls":[format!("{}/other",site.base),format!("{}/fail",site.base)]});
    let job = site.tool("writer", "crawl_theme", start.clone()).await;
    let args = json!({"job_id":job["job_id"]});
    assert_eq!(
        site.tool("writer", "crawl_theme", start.clone()).await["job_id"],
        job["job_id"]
    );
    let busy = site
        .post("operator", "themes", json!({"action":"run","name":"rust"}))
        .await
        .unwrap_err();
    assert!(!busy.contains(job["job_id"].as_str().unwrap()));
    let head = site.first_page(&job["job_id"]).await;
    assert_eq!(head["indexed"], 0);
    assert_eq!(
        site.find("reader", "rust", "extramarker").await["results"],
        json!([])
    );
    site.tool("writer", "cancel_job", args.clone()).await;
    assert_eq!(
        site.wait("writer", &job["job_id"]).await["status"],
        "cancelled"
    );
    assert!(
        site.post("reader", "resume_job", args.clone())
            .await
            .is_err()
    );
    site.tool("writer", "resume_job", args).await;
    let partial = site.wait("writer", &job["job_id"]).await;
    assert_eq!(partial["status"], "partially_completed", "{partial}");
    assert_eq!(partial["processed"], 2);
    assert_eq!(partial["errors"], 1);
    assert_eq!(partial["indexed"], 1);
    assert_ne!(partial["generation"], status["generation"]);
    assert_eq!(
        site.find("reader", "rust", "extramarker").await["results"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        site.find("reader", "rust", "isolationmarker").await["results"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        site.tool(
            "writer",
            "get_job_results",
            json!({"job_id":job["job_id"],"cursor":1})
        )
        .await["page"]["error_kind"]
            .is_string()
    );
    partial
}

async fn revoke_during_fetch(site: &Site, root: &Path, rust: &Value, id: &Value, partial: &Value) {
    // Revoke both the viewer and manager while a response is in flight.
    let in_flight = site
        .tool(
            "writer",
            "crawl_theme",
            json!({"name":"rust","urls":[format!("{}/slow",site.base)]}),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), site.entered.notified())
        .await
        .unwrap();
    let mut revised = rust.clone();
    revised["access"]["readers"] = json!([]);
    revised["access"]["managers"] = json!([]);
    site.save(revised).await;
    site.release.notify_one();
    let job_dir = root.join(in_flight["job_id"].as_str().unwrap());
    let start_wait = Instant::now();
    loop {
        let state: Value =
            serde_json::from_slice(&std::fs::read(job_dir.join("state")).unwrap()).unwrap();
        if state["progress"]["status"] == "failed" {
            break;
        }
        assert!(start_wait.elapsed() < Duration::from_secs(5), "{state}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!job_dir.join("0").exists());
    assert!(
        site.post(
            "reader",
            "search_theme",
            json!({"name":"rust","query":"isolationmarker"})
        )
        .await
        .is_err()
    );
    assert!(
        site.post("writer", "get_job_results", json!({"job_id":id}))
            .await
            .is_err()
    );
    assert!(
        site.post(
            "writer",
            "get_job_status",
            json!({"job_id":in_flight["job_id"]})
        )
        .await
        .is_err()
    );
    assert_eq!(
        site.tool("writer", "list_jobs", json!({})).await["jobs"],
        json!([])
    );
    assert_eq!(
        site.find("operator", "rust", "rejectedmarker").await["results"],
        json!([])
    );
    assert_eq!(
        site.find("operator", "rust", "isolationmarker").await["generation"],
        partial["generation"]
    );
    site.save(rust.clone()).await;
    assert!(
        site.post(
            "writer",
            "resume_job",
            json!({"job_id":in_flight["job_id"]})
        )
        .await
        .is_err()
    );
}

async fn withdraw_and_restrict(site: &Site, root: &Path, mut rust: Value, partial: &Value) {
    // A withdrawal is visible immediately. Cancelling the remainder cannot
    // restore the old generation, and a later refresh supersedes the cursor.
    // A private or named job cannot alter a different theme's existing copy.
    let mut mirror = rust.clone();
    mirror["name"] = json!("mirror");
    mirror["access"]["managers"] = json!([]);
    site.save(mirror).await;
    let copied = site
        .tool(
            "operator",
            "crawl_theme",
            json!({"name":"mirror","urls":[format!("{}/article",site.base)]}),
        )
        .await;
    assert_eq!(site.wait("operator", &copied["job_id"]).await["indexed"], 1);
    site.withdrawn.store(true, Ordering::SeqCst);
    let remove=site.tool("writer","crawl_theme",json!({"name":"rust","urls":[format!("{}/article",site.base),format!("{}/slow",site.base)]})).await;
    let args = json!({"job_id":remove["job_id"]});
    let head = site.first_page(&remove["job_id"]).await;
    assert_ne!(head["generation"], partial["generation"]);
    assert_eq!(
        site.find("reader", "rust", "isolationmarker").await["results"],
        json!([])
    );
    assert!(
        !site
            .tool("writer", "get_job_results", args.clone())
            .await
            .to_string()
            .contains("withdrawncanary")
    );
    site.tool("writer", "cancel_job", args.clone()).await;
    assert_eq!(
        site.wait("writer", &remove["job_id"]).await["status"],
        "cancelled"
    );
    let fresh = site
        .tool(
            "writer",
            "crawl_theme",
            json!({"name":"rust","urls":[format!("{}/other",site.base)]}),
        )
        .await;
    assert!(site.post("writer", "resume_job", args).await.is_err());
    assert_eq!(
        site.wait("writer", &fresh["job_id"]).await["status"],
        "completed"
    );
    assert_eq!(
        site.find("reader", "rust", "isolationmarker").await["results"],
        json!([])
    );
    assert_eq!(
        std::fs::read_dir(root.join("themes/rust/generations"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        site.find("reader", "mirror", "isolationmarker").await["results"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for (user, expected) in [("writer", 1), ("operator", 0)] {
        let shared = site
            .tool(
                user,
                "crawl_site",
                json!({"url":format!("{}/article",site.base),"max_pages":1,"index":true}),
            )
            .await;
        assert_eq!(site.wait(user, &shared["job_id"]).await["indexed"], 0);
        assert_eq!(
            site.find("reader", "mirror", "isolationmarker").await["results"]
                .as_array()
                .unwrap()
                .len(),
            expected,
            "{user}"
        );
    }
    rust["keywords"] = json!(["changed"]);
    site.save(rust).await;
    assert_eq!(
        site.find("reader", "rust", "extramarker").await["results"],
        json!([])
    );
}

async fn recrawl_converged_sources(site: &Site) {
    async fn run(site: &Site, name: &str, paths: &[&str]) -> Value {
        let urls = paths
            .iter()
            .map(|p| format!("{}/{p}", site.base))
            .collect::<Vec<_>>();
        let job = site
            .tool("writer", "crawl_theme", json!({"name":name,"urls":urls}))
            .await;
        let status = site.wait("writer", &job["job_id"]).await;
        assert_eq!(status["status"], "completed", "{status}");
        status
    }
    let mut theme = site.theme("rust");
    theme["max_depth"] = json!(0);
    for name in ["changing", "unrelated"] {
        theme["name"] = json!(name);
        site.save(theme.clone()).await;
    }
    assert_eq!(
        run(site, "changing", &["a", "b", "alias"]).await["indexed"],
        3
    );
    assert_eq!(run(site, "unrelated", &["b"]).await["indexed"], 1);
    for term in ["stalemarker", "oldaliasmarker"] {
        assert_eq!(
            site.find("reader", "changing", term).await["results"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    site.converged.store(true, Ordering::SeqCst);
    for paths in [["a", "b", "alias"], ["alias", "a", "b"]] {
        let recrawl = run(site, "changing", &paths).await;
        assert_eq!(recrawl["duplicates"], 2);
        assert_eq!(recrawl["indexed"], 1);
        let current = site.find("reader", "changing", "currentmarker").await;
        assert_eq!(current["generation"], recrawl["generation"]);
        assert_eq!(current["results"][0]["url"], format!("{}/a", site.base));
        for term in ["stalemarker", "oldaliasmarker"] {
            assert_eq!(
                site.find("reader", "changing", term).await["results"],
                json!([]),
                "{term}"
            );
        }
        let other = site.find("reader", "unrelated", "stalemarker").await;
        assert_eq!(other["results"][0]["url"], format!("{}/b", site.base));
    }
}

async fn check_visible_theme_requests(site: &Site) {
    site.save(json!({
        "name":"visibility", "seeds":[format!("{}/visibility",site.base)], "keywords":["Rust"],
        "restrict_css":"main", "max_depth":1,"max_pages":4,"per_host":4,
        "access":{"managers":["writer"],"readers":["reader"],"origins":["http://extras.example"]}
    }))
    .await;
    site.hits.lock().unwrap().clear();
    let job = site
        .tool("writer", "crawl_theme", json!({"name":"visibility"}))
        .await;
    let status = site.wait("writer", &job["job_id"]).await;
    let requests = site.hits.lock().unwrap().clone();
    println!("theme visibility requests={requests:?}");
    assert_eq!(requests, ["/visibility", "/visible"]);
    assert_eq!(status["status"], "completed", "{status}");
    assert_eq!(status["processed"], 2);
}
