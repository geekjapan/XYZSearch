// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use std::{path::Path, time::Duration};

#[derive(Clone, Copy)]
enum Expected {
    Read(&'static str, Option<&'static str>),
    Denied(&'static str),
}
use Expected::{Denied, Read};

const STATIC: &[(&str, Expected)] = &[
    ("/html", Read("htmlfixture", None)),
    ("/blocked", Denied("robots")),
    ("/noindex", Read("transientfixture", Some("noindex"))),
    ("/nofollow", Read("nofollowfixture", Some("nofollow"))),
    ("/nosnippet", Read("snippetfixture", Some("nosnippet"))),
    ("/challenge", Denied("challenge")),
    ("/login", Denied("login_required")),
    ("/forbidden", Denied("access_denied")),
    ("/busy", Denied("rate_limited")),
    ("/deleted", Denied("not_found")),
];
const RENDERED: &[(&str, Expected)] = &[
    ("/js", Read("renderedfixture", None)),
    ("/js-private", Read("transientfixture", Some("noindex"))),
    ("/js-check", Denied("challenge")),
];

impl Session {
    pub(super) async fn pages(&self, site: &origin::Site, rendered: bool) {
        let index =
            LocalIndex::open(Path::new(&site.searcher.settings.search.local_index_path)).unwrap();
        for &(path, expected) in if rendered { RENDERED } else { STATIC } {
            let url = format!("{}{path}", site.base);
            let permitted = self.enabled && path != "/blocked";
            assert!(!index.has_url(&url));
            let start = Instant::now();
            let page = self.invoke("resolve_source", json!({"input":url})).await;
            let expected_read = if self.enabled {
                expected
            } else {
                Denied("fetch_required")
            };
            assert!(page["discovery_url"] == url);
            assert!(page["elapsed_ms"].is_u64() && page["checked_at"].is_string());
            assert!(page["alternatives"].as_array().unwrap().is_empty());
            let scope = match expected_read {
                Read(marker, rule) => {
                    assert_eq!(
                        page["scope"], "body",
                        "{path} reason={}",
                        page["error_kind"]
                    );
                    assert_eq!(page["restrictions"], json!(rule));
                    assert!(page["text"].as_str().unwrap().contains(marker));
                    assert!(page["source_url"] == url && page["retrieved_at"].is_string());
                    assert!(page["error_kind"].is_null());
                    rule.unwrap_or("body")
                }
                Denied(reason) => {
                    assert_eq!(page["scope"], "unavailable", "{path}");
                    assert_eq!(page["error_kind"], reason, "{path}");
                    assert!(page["reason"].is_string());
                    assert!(
                        page["text"].is_null()
                            && page["source_url"].is_null()
                            && page["retrieved_at"].is_null()
                    );
                    reason
                }
            };
            self.verify(
                start,
                &format!("read{path}"),
                scope,
                permitted.then_some(path),
            );
            index.reload().unwrap();
            assert!(!index.has_url(&url), "read mutated the index");
            let start = Instant::now();
            let outcome = self.crawl(&url, expected, &index).await;
            self.verify(
                start,
                &format!("job{path}"),
                outcome,
                permitted.then_some(path),
            );
        }
    }

    async fn crawl(&self, url: &str, expected: Expected, index: &LocalIndex) -> &'static str {
        let args = json!({"url":url,"index":true,"max_pages":2,"max_depth":1});
        if !self.enabled {
            let Ok(result) = self.client.call_tool(tool("crawl_site", args)).await else {
                panic!("MCP transport failed on denied crawl")
            };
            assert!(result.is_error.unwrap_or(false));
            assert!(
                serde_json::to_string(&result)
                    .unwrap()
                    .contains("insufficient job permissions")
            );
            return "access_denied";
        }
        let queued = self.invoke("crawl_site", args).await;
        let job = json!({"job_id":queued["job_id"]});
        let status = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let status = self.invoke("get_job_status", job.clone()).await;
                if !matches!(status["status"].as_str(), Some("queued" | "running")) {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("job did not finish");
        assert_eq!(status["processed"], 1);
        let result = self.invoke("get_job_results", job).await;
        let page = &result["page"];
        assert!(page["url"] == url && page["requested_url"] == url);
        let kept = matches!(expected, Read(_, None | Some("nofollow" | "nosnippet")));
        assert_eq!(status["indexed"], usize::from(kept));
        index.reload().unwrap();
        assert_eq!(index.has_url(url), kept);
        match expected {
            Read(marker, rule) => {
                assert_eq!(status["status"], "completed");
                assert_eq!(page["robots"], json!(rule));
                if !kept {
                    assert!(page["markdown"].is_null() && page["digest"].is_null());
                    assert!(!result.to_string().contains(marker));
                    return "noindex";
                }
                assert!(page["markdown"].as_str().unwrap().contains(marker));
                if rule == Some("nosnippet") {
                    let hits = index.search(marker, 10).unwrap();
                    assert_eq!(hits.len(), 1);
                    assert!(hits[0].snippet.is_empty());
                }
                "indexed"
            }
            Denied(reason) => {
                assert_eq!(status["status"], "failed");
                let error = if reason == "not_found" {
                    "upstream"
                } else {
                    reason
                };
                assert_eq!(page["error_kind"], error);
                assert!(page["markdown"].is_null() && page["digest"].is_null());
                error
            }
        }
    }
}
