// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::fetch::PageReader;

fn config(seed: &str) -> Theme {
    serde_json::from_value(json!({
        "name": "reference", "keywords": ["rust"], "seeds": [seed],
        "exclude": ["blocked.example."], "include_feeds": true,
        "max_pages": 4, "max_depth": 2, "per_host": 4,
        "stop_when": {"required_terms": ["ownership", "borrowed"], "min_pages": 2,
                      "min_gain_percent": 100, "low_gain_pages": 1}
    }))
    .unwrap()
}

#[test]
fn exclusions_outrank_admission_and_invalid_selectors_are_rejected() {
    let mut theme = config("https://docs.example/");
    theme.validate().unwrap();
    assert!(!theme.admit("https://child.blocked.example/rust", &BTreeSet::new()));
    theme.restrict_css = Some("main[".to_string());
    assert!(theme.validate().is_err());
    theme.restrict_css = None;
    theme.per_host = 1;
    assert!(!theme.admit(
        "https://docs.example/page",
        &BTreeSet::from(["https://docs.example/".into()])
    ));
    assert!(config("https://blocked.example/").validate().is_err());
}

/// Exercise file-backed resumption, real index writes and the ordinary page
/// reader without sharing configuration or job directories with other tests.
#[tokio::test]
async fn interrupted_theme_reaches_the_same_goal_and_keeps_unvisited_pages() {
    if std::env::var_os("XYZ_THEME_TEST_CHILD").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mcp::jobs::themes::tests::interrupted_theme_reaches_the_same_goal_and_keeps_unvisited_pages"])
            .current_dir(tmp.path())
            .env_clear()
            .env("XYZ_THEME_TEST_CHILD", "1")
            .env("XYZ_ALLOW_FETCH", "1")
            .env("XYZ_ALLOW_INDEX", "1")
            .output().unwrap();
        let out = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && out.contains("1 passed"), "{out}");
        return;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let host = "docs.example";
    let origin = format!("http://{host}:{}", addr.port());
    let app = Router::new()
        .route("/robots.txt", get(|| async {"User-agent: *\nDisallow: /private\n"}))
        .route("/", get(|| async {Html(r#"<html lang="en"><head>
            <link rel="alternate" type="application/rss+xml" href="/feed.xml"></head>
            <body><main>Rust ownership rules and a compiler guide.</main>
            <a href="https://child.blocked.example/rust">Rust</a></body></html>"#)}))
        .route("/feed.xml", get(|| async {([("Content-Type", "application/rss+xml")],
            "<rss><channel><item><link>/second</link></item><item><link>/last</link></item></channel></rss>")}))
        .route("/second", get(|| async {Html("<main>Rust ownership rules and a compiler guide with borrowed data.</main>")}));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut expected = None;
    for interrupt in [false, true] {
        let mut theme = config(&format!("{origin}/"));
        theme.validate().unwrap();
        let mut job = Checkpoint::create(
            theme.seeds.clone(),
            Walk {
                url: String::new(),
                index: true,
                notify: false,
                include_paths: vec![],
                max_depth: theme.max_depth,
                max_pages: theme.max_pages,
            },
        )
        .unwrap();
        let folder = dir(&job.progress.job_id).unwrap();
        fs::create_dir_all(&folder).unwrap();
        let shared = folder.join("shared");
        let theme_index = path(&theme.name).unwrap().join("index");
        let untouched = format!("{origin}/last");
        for index in [&shared, &theme_index] {
            let db = LocalIndex::open_for_write(index).unwrap();
            db.add(&Page {
                url: &untouched,
                title: "Untouched",
                body: "Do not remove",
                lang: "en",
                snippet: "",
            })
            .unwrap();
            db.commit().unwrap();
        }
        job.theme = Some(theme);
        let mut probe: Checkpoint =
            serde_json::from_value(serde_json::to_value(&job).unwrap()).unwrap();
        probe.frontier.clear();
        let feed = format!("{origin}/feed.xml");
        probe.enqueue(
            1,
            vec![(feed.clone(), discovery::Listing::Feed)],
            (0..12).map(|n| format!("{origin}/generic{n}")).collect(),
            None,
        );
        probe.listings.remove(&feed);
        probe.frontier.pop_front();
        let next = format!("{origin}/post");
        probe.enqueue(2, vec![], vec![next.clone()], None);
        assert!(
            probe.seen.contains(&next),
            "the seed must leave space for feed entries"
        );
        let reader = PageReader::new(
            &crate::settings::Settings::defaults().outgoing,
            &[(host.into(), addr)],
        )
        .unwrap();
        let index = shared.to_str().unwrap().to_owned();
        if interrupt {
            let persisted = async {
                loop {
                    if let Ok(saved) = load(&folder)
                        && saved.progress.processed == 1
                    {
                        break saved;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            };
            let saved = tokio::select! {
                result = job.run(&folder, &reader, index.clone(), false) => panic!("did not checkpoint: {result:?}"),
                saved = persisted => saved,
            };
            assert_eq!(saved.listings.len(), 1);
            job = saved;
        }
        job.run(&folder, &reader, index, false).await.unwrap();
        let report = job.progress.exploration.unwrap();
        assert_eq!(
            report.reason.as_deref(),
            Some("coverage_saturated"),
            "{report:?}"
        );
        assert_eq!(
            (
                job.progress.processed,
                job.progress.indexed,
                report.listings
            ),
            (3, 2, 1)
        );
        assert!(job.progress.status == Phase::PartiallyCompleted);
        assert_eq!(job.frontier.front().unwrap().0, untouched);
        assert!(!folder.join("3").exists());
        for index in [&shared, &theme_index] {
            assert!(LocalIndex::open(index).unwrap().has_url(&untouched));
        }
        if let Some(prior) = &expected {
            assert_eq!(prior, &report);
        }
        expected = Some(report);
    }
}
