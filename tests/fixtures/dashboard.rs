// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

const GENERATION: &str = "abcdecafabcdecafabcdecafabcdecaf";
const JOB: &str = "00aabbcc11223344556677889911eeff";

fn build_jobs(folder: &Path) {
    let theme = folder.join("themes").join("技術資料");
    fs::create_dir_all(&theme).unwrap();
    let config = json!({"name":"技術資料", "keywords":["private-term"],
        "seeds":["https://example.com/private-seed"],"max_pages":12,"max_depth":1,"per_host":4,
        "interval_hours":12});
    fs::write(theme.join("theme.json"), config.to_string()).unwrap();
    fs::write(theme.join("latest"), JOB).unwrap();
    fixture(&theme.join("index"));
    let mut urls = rustxng::crawler::metadata::UrlMetaStore::default();
    urls.record_check(
        "https://example.com/private-seed",
        1700000000,
        1,
        None,
        None,
        false,
        None,
        &Default::default(),
    );
    urls.save(&theme).unwrap();
    for (id, status, processed, errors) in [
        (JOB, "partially_completed", 6, 4),
        ("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "completed", 0, 0),
        ("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "failed", 2, 1),
        ("cccccccccccccccccccccccccccccccc", "running", 2, 0),
        ("dddddddddddddddddddddddddddddddd", "failed", 2, 2),
        ("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", "completed", 1, 2),
    ] {
        let job = folder.join(id);
        fs::create_dir_all(&job).unwrap();
        let mut state = json!({"owner":"private-owner","progress":{"job_id":id,"status":status,
            "processed":processed,"errors":errors,"indexed":0,"message":"private-message"}});
        if id == JOB {
            state["theme"] = config.clone();
            state["progress"]["completed_at_ms"] = json!(i64::MAX);
            state["progress"]["exploration"] = json!({"remaining":3, "reason":"page_budget",
                "failures":{"challenge":1,"robots":1,"rate_limited":1,"private-string":1}});
        }
        if status == "running" {
            fs::File::create(job.join("lock")).unwrap();
        }
        if id.starts_with('d') {
            state["progress"]["expires_at_ms"] = json!(1);
        }
        fs::write(job.join("state"), state.to_string()).unwrap();
    }
    let isolated = folder.join("themes").join("分離資料");
    fs::create_dir_all(isolated.join("generations")).unwrap();
    let mut managed = config.clone();
    managed["name"] = json!("分離資料");
    managed["access"] = json!({"readers":["private-name"]});
    fs::write(isolated.join("theme.json"), managed.to_string()).unwrap();
    fs::File::create(isolated.join("lock")).unwrap();
    fs::write(isolated.join("current.json"), json!(GENERATION).to_string()).unwrap();
    fixture(&isolated.join("generations").join(GENERATION));

    let empty = folder.join("themes").join("空の資料");
    fs::create_dir_all(&empty).unwrap();
    let mut second = config;
    second["name"] = json!("空の資料");
    fs::write(empty.join("theme.json"), second.to_string()).unwrap();
    let index = LocalIndex::open_for_write(&empty.join("index")).unwrap();
    index.commit().unwrap();
}

fn build_gateway(path: &Path) {
    let now = rustxng::localindex::schedule::unix_now();
    let mut command = Command::new("python3")
        .args(["tools/retirement.py", "--dashboard"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = command.stdin.take().unwrap();
    for (backend, reason, ago) in [
        ("xyzsearch", "native", 86400),
        ("firecrawl", "unsupported_locale", 86400),
        ("xyzsearch", "native", 0),
        ("standby", "primary_unreachable", 0),
        ("none", "blocked", 0),
    ] {
        let status = if backend == "none" { 403 } else { 200 };
        let line = json!({"MESSAGE":format!("backend={backend} route=search status={status} ms=1 reason={reason}"),
            "__REALTIME_TIMESTAMP":((now-ago)*1000000).to_string(), "extra":"private-gateway"});
        writeln!(input, "{line}").unwrap();
    }
    writeln!(input, "private-malformed").unwrap();
    drop(input);
    let output = command.wait_with_output().unwrap();
    assert!(output.status.success());
    fs::write(path, output.stdout).unwrap();
}

pub(super) fn run_fixture(mode: &str) {
    let folder = tempfile::tempdir().unwrap();
    let jobs = folder.path().join("jobs");
    let gateway = folder.path().join("gateway.json");
    let mut command = Command::new(std::env::current_exe().unwrap());
    if matches!(mode, "data" | "ui") {
        build_jobs(&jobs);
        build_gateway(&gateway);
        command.env("XYZ_DASHBOARD_GATEWAY", gateway);
    } else {
        command.env_remove("XYZ_DASHBOARD_GATEWAY");
    }
    let result = command
        .args([
            "--ignored",
            "--exact",
            "files::fixture_worker",
            "--nocapture",
        ])
        .env("XYZ_JOB_DIR", jobs)
        .env("XYZ_DASHBOARD_TEST", mode)
        .env("XYZ_TOOLS", "full")
        .env_remove("XYZ_ALLOW_FETCH")
        .env_remove("XYZ_ALLOW_INDEX")
        .env_remove("XYZ_QDRANT_URL")
        .env_remove("XYZ_WEBHOOK_URL")
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn known_job_and_gateway_counts_do_not_expose_credentials_or_page_data() {
    run_fixture("data");
}

#[test]
#[ignore = "requires Playwright Chromium on NODE_PATH"]
fn render_admin_dashboard() {
    run_fixture("ui");
}

#[tokio::test]
#[ignore = "internal child, requires generated checkpoint fixtures"]
async fn fixture_worker() {
    let Ok(mode) = std::env::var("XYZ_DASHBOARD_TEST") else {
        return;
    };
    match mode.as_str() {
        "api" => return check_access().await,
        "disabled" => return check_disabled().await,
        "measure" => return measure().await,
        "data" | "ui" => {}
        _ => return,
    }
    let dir = tempfile::tempdir().unwrap();
    fixture(dir.path());
    let state = instance(dir.path(), true);
    let app = router(state.clone());
    for text in ["needle", "needle", "private-miss"] {
        let request = SearchRequest::new(Query::parse(text, &state.searcher.registry, &[]));
        state.searcher.search(request).await;
    }
    let (status, _) = request(
        &app,
        "/api/v1/tools/search",
        READER,
        Some(json!({"query":"needle","mode":"local"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let report = dashboard(&app).await;
    assert!(!report.to_string().contains(JOB));
    assert_eq!(report["gateway"]["days"][0]["firecrawl"], 1);
    assert_eq!(report["gateway"]["days"][1]["standby"], 1);
    assert_eq!(report["gateway"]["days"][1]["requests"], 3);
    assert_eq!(report["gateway"]["unclassified"], 1);
    let jobs = &report["crawl"]["jobs"];
    for key in ["completed", "partially_completed", "paused", "failed"] {
        assert_eq!(jobs[key], 1, "{key}");
    }
    let themes = report["crawl"]["themes"].as_array().unwrap();
    assert_eq!(themes.len(), 3);
    let isolated = themes
        .iter()
        .find(|item| item["name"] == "分離資料")
        .unwrap();
    assert_eq!(isolated["index"]["generation"], GENERATION);
    assert_eq!(isolated["index"]["documents"], 3);
    assert_eq!(jobs["unknown"], 1);
    assert_eq!(
        jobs["stops"],
        json!({"page_budget":1,"interrupted":1,"unknown":2})
    );
    let theme = themes
        .iter()
        .find(|item| item["name"] == "技術資料")
        .unwrap();
    assert_eq!(theme["index"]["documents"], 3);
    assert_eq!(theme["index"]["languages"]["ja"], 1);
    assert_eq!(theme["due"], 1);
    let latest = &theme["latest"];
    assert!(latest["completed_at"].is_null());
    assert_eq!(latest["successes"], 2);
    assert_eq!(latest["remaining"], 3);
    assert_eq!(latest["errors"], 4);
    assert_eq!(
        latest["reasons"],
        json!({"challenge":1,"robots":1,"rate_limited":1,"unknown":1})
    );
    let empty = themes
        .iter()
        .find(|item| item["name"] == "空の資料")
        .unwrap();
    assert_eq!(empty["index"]["documents"], 0);
    assert!(empty["due"].is_null());
    assert_eq!(empty["latest"]["state"], "not_run");
    if mode == "ui" {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let result = tokio::task::spawn_blocking(move || {
            Command::new("node")
                .arg("tools/test_admin_dashboard.cjs")
                .arg(format!("http://{address}"))
                .status()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(result.success());
    }
}
