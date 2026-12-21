// SPDX-License-Identifier: AGPL-3.0-or-later
//! Repeated offline /crawl traffic against an in-process loopback origin.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::future::try_join_all;
use http_body_util::BodyExt;
use rustxng::crawl::body_digest;
use rustxng::fetch::PageReader;
use rustxng::web::{AppState, feeds::escape, router};
use rustxng::{Searcher, Settings};
use serde_json::json;
use tower::ServiceExt;

const HOST: &str = "revisit.example";
const CRAWLS: usize = 3;
const PAGES_PER_CRAWL: usize = 6;
const PER_LANGUAGE: usize = CRAWLS * PAGES_PER_CRAWL / 2;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(serde::Deserialize)]
struct Document {
    lang: String,
    body: String,
}

struct Page {
    lang: String,
    path: String,
    html: Bytes,
    digest: String,
    hits: AtomicUsize,
}

fn pages(input: &Path) -> Result<Vec<Page>> {
    let mut en = Vec::new();
    let mut ja = Vec::new();
    for line in BufReader::new(fs::File::open(input)?).lines() {
        let doc: Document = serde_json::from_str(&line?).map_err(|_| "invalid document")?;
        let group = match doc.lang.as_str() {
            "en" => &mut en,
            "ja" => &mut ja,
            _ => continue,
        };
        if group.len() < PER_LANGUAGE && !doc.body.trim().is_empty() {
            group.push(doc);
        }
        if en.len() == PER_LANGUAGE && ja.len() == PER_LANGUAGE {
            break;
        }
    }
    if en.len() != PER_LANGUAGE || ja.len() != PER_LANGUAGE {
        return Err(
            format!("need {PER_LANGUAGE} nonempty documents per language (en and ja)").into(),
        );
    }

    let mut pages = Vec::new();
    for doc in en.into_iter().zip(ja).flat_map(|(a, b)| [a, b]) {
        let id = pages.len();
        let mut html = format!(
            "<html lang=\"{}\"><body><article><p>{}</p></article>",
            doc.lang,
            escape(&doc.body)
        );
        if id % PAGES_PER_CRAWL == 0 {
            for child in id + 1..id + PAGES_PER_CRAWL {
                html.push_str(&format!("<a href=\"/{child}\">{child}</a>"));
            }
        }
        html.push_str("</body></html>");
        pages.push(Page {
            lang: doc.lang,
            path: format!("/{id}"),
            digest: body_digest(html.as_bytes()),
            html: html.into(),
            hits: AtomicUsize::new(0),
        });
    }
    Ok(pages)
}

struct Site {
    authority: String,
    pages: Vec<Page>,
    robots: AtomicUsize,
    unexpected: AtomicUsize,
}

async fn origin(State(site): State<Arc<Site>>, request: Request<Body>) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    let uri = request.uri();
    if request.method() == Method::GET && host == Some(&site.authority) && uri.query().is_none() {
        if uri.path() == "/robots.txt" {
            site.robots.fetch_add(1, Relaxed);
            return "User-agent: *\nAllow: /\n".into_response();
        }
        if let Some(page) = site.pages.iter().find(|p| p.path == uri.path()) {
            page.hits.fetch_add(1, Relaxed);
            return (
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                page.html.clone(),
            )
                .into_response();
        }
    }
    site.unexpected.fetch_add(1, Relaxed);
    StatusCode::NOT_FOUND.into_response()
}

async fn crawl(app: &Router, authority: &str, group: &[Page]) -> Result<()> {
    let seed = format!("http://{authority}{}", group[0].path);
    let request = Request::builder()
        .uri(format!("/crawl?url={seed}&depth=1&limit={}", group.len()))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    if response.status() != StatusCode::OK {
        return Err(format!("/crawl failed with HTTP {}", response.status()).into());
    }
    let bytes = response.into_body().collect().await?.to_bytes();
    let report: serde_json::Value = serde_json::from_slice(&bytes)?;
    let entries = report["pages"].as_array().ok_or("missing pages")?;
    if report["truncated"] != false || report["errors"] != json!([]) || entries.len() != group.len()
    {
        return Err("incomplete crawl".into());
    }
    for (entry, page) in entries.iter().zip(group) {
        if entry["url"] != format!("http://{authority}{}", page.path)
            || entry["status"] != "ok"
            || entry["language"] != page.lang
            || entry["digest"] != page.digest
            || entry["markdown"]
                .as_str()
                .is_none_or(|text| text.trim().is_empty())
        {
            return Err("unexpected page or failed body retrieval".into());
        }
    }
    Ok(())
}

async fn batches(app: Router, site: &Site, control: &Path) -> Result<()> {
    let mut batches = 0;
    while !control.join("stop").try_exists()? {
        let work = site
            .pages
            .chunks(PAGES_PER_CRAWL)
            .map(|group| crawl(&app, &site.authority, group));
        let result = tokio::time::timeout(Duration::from_secs(6), try_join_all(work))
            .await
            .unwrap_or_else(|_| Err("crawl batch timed out".into()));
        batches += 1;
        let robots = site.robots.load(Relaxed);
        let mut errors =
            site.unexpected.load(Relaxed) + usize::from(robots == 0) + usize::from(result.is_err());
        let mut en = 0;
        let mut ja = 0;
        for page in &site.pages {
            let hits = page.hits.load(Relaxed);
            errors += usize::from(hits != batches);
            if page.lang == "en" {
                en += hits;
            } else {
                ja += hits;
            }
        }
        let snapshot = json!({
            "batches": batches, "pages": en + ja, "robots": robots, "errors": errors,
            "languages": { "en": en, "ja": ja },
        });
        let file = tempfile::NamedTempFile::new_in(control)?;
        serde_json::to_writer(&file, &snapshot)?;
        file.persist(control.join("progress.json"))?;
        result?;
        if errors != 0 {
            return Err("unexpected origin requests or missing fetches".into());
        }
    }
    Ok(())
}

async fn replay(input: &Path, control: &Path) -> Result<()> {
    fs::create_dir_all(control)?;
    if fs::read_dir(control)?.next().is_some() {
        return Err("control directory must be empty".into());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let site = Arc::new(Site {
        authority: format!("{HOST}:{}", address.port()),
        pages: pages(input)?,
        robots: AtomicUsize::new(0),
        unexpected: AtomicUsize::new(0),
    });
    let upstream = Router::new().fallback(origin).with_state(Arc::clone(&site));
    let mut searcher = Searcher::new(Settings::default())?;
    searcher.page_reader = PageReader::new(&searcher.settings.outgoing, &[(HOST.into(), address)])?;
    let app = router(AppState::new(searcher));
    tokio::select! {
        _ = axum::serve(listener, upstream) => Err("origin stopped".into()),
        result = batches(app, &site, control) => result,
    }
}

#[tokio::main(worker_threads = 3)]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, control] = args.as_slice() else {
        return Err("usage: revisit <pages.jsonl> <empty-control-directory>".into());
    };
    tokio::time::timeout(
        Duration::from_secs(180),
        replay(Path::new(input), Path::new(control)),
    )
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(input: &Path) -> Result<()> {
        let body = "Sample 本文 & <a href='/outside'>text</a>";
        let pair = ["en", "ja"].map(|lang| {
            json!({"lang": lang, "body":body, "url":"https://ignored.invalid/"}).to_string() + "\n"
        });
        fs::write(input, pair.concat().repeat(9))?;
        Ok(())
    }

    #[tokio::test]
    async fn refuses_to_reuse_an_old_run() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("pages.jsonl");
        sample(&input)?;
        let control = dir.path().join("control");
        fs::create_dir(&control)?;
        fs::write(control.join("stop"), "")?;
        assert!(replay(&input, &control).await.is_err());
        assert!(!control.join("progress.json").try_exists()?);
        Ok(())
    }

    #[tokio::test]
    async fn revisits_both_languages_until_stopped() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("pages.jsonl");
        sample(&input)?;
        let control = dir.path().join("control");
        let stop = async {
            let progress = control.join("progress.json");
            loop {
                if progress.try_exists()? {
                    let data: serde_json::Value = serde_json::from_slice(&fs::read(&progress)?)?;
                    if data["batches"].as_u64().unwrap() >= 2 {
                        fs::write(control.join("stop"), "")?;
                        return Ok::<_, Box<dyn std::error::Error>>(());
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::try_join!(replay(&input, &control), stop)
        })
        .await??;

        let data: serde_json::Value =
            serde_json::from_slice(&fs::read(control.join("progress.json"))?)?;
        let batches = data["batches"].as_u64().unwrap();
        assert!(batches >= 2);
        assert_eq!(
            data,
            serde_json::json!({
                "batches": batches, "pages": 18 * batches, "errors": 0, "robots": 1,
                "languages": {"en": 9 * batches, "ja": 9 * batches},
            })
        );
        Ok(())
    }
}
