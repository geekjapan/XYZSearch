// SPDX-License-Identifier: AGPL-3.0-or-later
//! Drive the real Python SDK across disposable server restarts. The test-only
//! resolver maps a single public name to the in-process HTTP fixture.
use axum::{
    Router,
    extract::Path,
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::get,
};
use rustxng::{
    Settings,
    aggregator::Searcher,
    fetch::PageReader,
    settings::AgentAccess,
    web::{AppState, router},
};
use std::time::Duration;
use tokio::net::TcpListener;

#[test]
#[ignore = "requires firecrawl-py 4.63.0"]
fn python_sdk_lifecycle() {
    let python = std::env::var_os("FIRECRAWL_SDK_PYTHON").unwrap_or_else(|| "python3".into());
    let result = std::process::Command::new(python)
        .arg("tools/test_sdk_lifecycle.py")
        .arg(std::env::current_exe().unwrap())
        .status()
        .unwrap();
    assert!(result.success());
}

#[tokio::test]
#[ignore = "private subprocess of python_sdk_lifecycle"]
async fn sdk_fixture() {
    let Some(file) = std::env::var_os("XYZ_SDK_TEST_PORTS") else {
        return;
    };
    let site = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let source = site.local_addr().unwrap();
    let fixture = Router::new()
        .route(
            "/robots.txt",
            get(|| async { "User-agent: *\nDisallow: /denied\n" }),
        )
        .route(
            "/",
            get(|| async {
                let mut links = String::from("<title>Manual</title><p>Searchable manual.</p>");
                for n in 1..=11 {
                    links.push_str(&format!(r#"<a href="/chapter/{n}">Chapter {n}</a>"#));
                }
                Html(links)
            }),
        )
        .route(
            "/chapter/{n}",
            get(|Path(n): Path<u8>| async move {
                Html(format!(
                    "<title>Chapter {n}</title><p>Chapter {n} instructions.</p>"
                ))
            }),
        )
        .route(
            "/slow/{n}",
            get(|Path(n): Path<u8>| async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                Html(format!("<title>Slow {n}</title><p>Manual {n}.</p>"))
            }),
        )
        .route(
            "/missing",
            get(|| async { StatusCode::NOT_FOUND.into_response() }),
        );
    tokio::spawn(async move { axum::serve(site, fixture).await.unwrap() });

    let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = api.local_addr().unwrap();
    let mut settings = Settings::defaults();
    settings.engines.clear();
    settings.search.wikipedia_index_path.clear();
    settings.search.local_index_path.clear();
    settings.server.secret_key = "fixture-only".into();
    if std::env::var_os("XYZ_SDK_MODEL").is_some() {
        settings.research.enabled = true;
        settings.research.base_url = "http://127.0.0.1:8090/v1".into();
        settings.research.api_key = "fixture-only".into();
        settings.research.model = "fixture-only".into();
    }
    settings.mcp.auth_token = "xyz_sdk_fixture".into();
    settings.mcp.agents.push(AgentAccess {
        name: "second".into(),
        token: "xyz_second_fixture".into(),
        fetch: true,
        tools: [
            "get_job_status",
            "get_job_results",
            "cancel_job",
            "list_jobs",
            "resume_job",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        ..Default::default()
    });
    let mut searcher = Searcher::new(settings).unwrap();
    searcher.page_reader = PageReader::new(
        &searcher.settings.outgoing,
        &[("example.org".into(), source)],
    )
    .unwrap();
    let mut state = AppState::new(searcher);
    state.base_url = Some(format!("http://{address}"));
    let app = router(state);
    std::fs::write(file, format!("{} {}", address.port(), source.port())).unwrap();
    axum::serve(api, app).await.unwrap();
}
