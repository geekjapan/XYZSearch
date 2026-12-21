// SPDX-License-Identifier: AGPL-3.0-or-later
//! Test executable only. No DNS overrides or timing headers in production.
use super::fixture;
use axum::{
    Router,
    extract::Request,
    http::{Method, Uri, header},
    middleware::{Next, from_fn},
    routing::get,
};
use rustxng::{
    aggregator::Searcher,
    fetch::PageReader,
    settings::{AgentAccess, PageRendererFallback, Settings},
    web::{AppState, router},
};
use std::{
    env, fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "isolated loopback trial only, requires a copy of the index and ephemeral credentials"]
async fn serve() {
    let token = fs::read_to_string("token").unwrap();
    let agent = fs::read_to_string("agent").unwrap();
    assert!(token.starts_with("xyz_") && agent.starts_with("xyz_") && token != agent);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://example.com:{}", address.port());
    let gets = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&gets);
    let fixture_server = Router::new()
        .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
        .fallback(get(move |method: Method, uri: Uri| {
            if method == Method::GET {
                count.fetch_add(1, Ordering::Relaxed);
                println!("trial_document_get");
            }
            async move {
                let (mime, body) = fixture(uri.path().trim_start_matches('/'));
                (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "public,max-age=60"),
                    ],
                    body,
                )
            }
        }));
    tokio::spawn(async move { axum::serve(listener, fixture_server).await.unwrap() });
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.local_index_path = fs::canonicalize("index")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    settings.search.wikipedia_index_path.clear();
    settings.search.embedding_url.clear();
    settings.mcp.auth_token = token.clone();
    settings.server.secret_key = token;
    settings.mcp.http = true;
    settings.mcp.agents.push(AgentAccess {
        name: "trial".to_owned(),
        token: agent,
        fetch: true,
        tools: ["read_page", "multi_search", "search"]
            .into_iter()
            .map(String::from)
            .collect(),
        ..Default::default()
    });
    let mut searcher = Searcher::new(settings).unwrap();
    let render = env::var("XYZ_RENDER_URL").unwrap();
    let port: u16 = render
        .strip_prefix("http://127.0.0.1:")
        .unwrap()
        .parse()
        .unwrap();
    assert!(port >= 1024);
    let ttl = match env::var("XYZ_TRIAL_CACHE").as_deref() {
        Ok("yes") => 60,
        Ok("no") => 0,
        _ => panic!("select a cache policy"),
    };
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.com".into(), address)],
    )
    .unwrap()
    .with_cache_ttl(Duration::from_secs(ttl))
    .with_renderer(
        vec![
            "python3".into(),
            fs::canonicalize("render.py")
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned(),
        ],
        PageRendererFallback::None,
    );
    let ready = Arc::new(AtomicUsize::new(0));
    let app = router(AppState::new(searcher)).layer(from_fn(move |req: Request, next: Next| {
        let gets = Arc::clone(&gets);
        let ready = Arc::clone(&ready);
        async move {
            let probe = req.uri().path() == "/readyz";
            let before = gets.load(Ordering::Relaxed);
            let start = Instant::now();
            let mut res = next.run(req).await;
            let elapsed = start.elapsed().as_micros() as usize;
            // Trial uses exactly one client and one outstanding request.
            if probe {
                ready.store(elapsed, Ordering::Relaxed);
            } else {
                res.headers_mut().insert("x-trial-app-us", elapsed.into());
                res.headers_mut()
                    .insert("x-trial-ready-us", ready.swap(0, Ordering::Relaxed).into());
                res.headers_mut().insert(
                    "x-trial-gets",
                    (gets.load(Ordering::Relaxed) - before).into(),
                );
            }
            res
        }
    }));
    let host = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fs::write("page.html", fixture("dynamic").1).unwrap();
    fs::write(
        "ready.tmp",
        format!("{}\n{origin}\n", host.local_addr().unwrap().port()),
    )
    .unwrap();
    fs::rename("ready.tmp", "ready").unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(7200), async {
        axum::serve(host, app).await
    })
    .await;
}
