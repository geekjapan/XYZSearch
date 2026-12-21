// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::{localindex::LocalIndex, web::crawl_api::CrawledPage};
use reqwest::{Client, StatusCode};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, time::Duration};

mod offline;

const CANDIDATES: usize = 40;

pub(super) fn offline_enabled() -> bool {
    [
        "XYZ_VECTOR_SCOPE",
        "XYZ_VECTOR_GENERATION",
        "XYZ_VECTOR_PYTHON",
        "XYZ_VECTOR_MODELS",
        "XYZ_VECTOR_MODEL",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some())
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
struct Document {
    url: String,
    title: String,
    snippet: String,
}

#[derive(Serialize, JsonSchema)]
struct Ranked {
    #[serde(flatten)]
    document: Document,
    score: f64,
}

#[derive(Serialize, JsonSchema)]
struct Matches {
    results: Vec<Ranked>,
    warning: Option<String>,
    /// Actual retrieval method after any fallback.
    ranking: &'static str,
    notice: &'static str,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Find {
    query: String,
    /// Use "local" to disable any external embedding endpoint.
    #[serde(default)]
    mode: String,
    /// Exact name of the server's configured offline theme.
    theme: Option<String>,
    /// Same language preference as local keyword search, for example "ja-JP".
    #[serde(default)]
    language: String,
    /// Force keyword retrieval within the same local scope.
    #[serde(default)]
    keywords_only: bool,
    /// Local vector worker budget, including queue and startup time.
    #[schemars(range(min = 1, max = 10000))]
    timeout_ms: Option<u64>,
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 10))]
    limit: usize,
}

struct Vectors {
    client: Client,
    collection: String,
    embeddings: String,
    model: String,
}

fn http(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

impl Vectors {
    fn configured() -> Result<Option<Self>, String> {
        let base = std::env::var("XYZ_QDRANT_URL").unwrap_or_default();
        if base.trim().is_empty() {
            return Ok(None);
        }
        let model = std::env::var("XYZ_EMBED_MODEL").unwrap_or_default();
        if model.trim().is_empty() {
            return Err("Set XYZ_EMBED_MODEL for Qdrant".into());
        }
        let llm = std::env::var("XYZ_LLM_URL").unwrap_or_else(|_| "http://ollama:11434/v1".into());
        let hash = format!(
            "{:016x}",
            u64::from_be_bytes(Sha256::digest(&model)[..8].try_into().unwrap())
        );
        Ok(Some(Self {
            client: Client::builder()
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(http)?,
            collection: format!(
                "{}/collections/xyzsearch_{}",
                base.trim_end_matches('/'),
                hash
            ),
            embeddings: format!("{}/embeddings", llm.trim_end_matches('/')),
            model,
        }))
    }

    async fn embed(&self, input: &str) -> Result<Vec<f32>, String> {
        #[derive(Deserialize)]
        struct Item {
            embedding: Vec<f32>,
        }
        #[derive(Deserialize)]
        struct Response {
            data: Vec<Item>,
        }
        let response = self
            .client
            .post(&self.embeddings)
            .json(&json!({"model":self.model,"input":input}))
            .send()
            .await
            .map_err(http)?
            .error_for_status()
            .map_err(http)?
            .json::<Response>()
            .await
            .map_err(http)?;
        response
            .data
            .into_iter()
            .next()
            .map(|item| item.embedding)
            .filter(|v| !v.is_empty() && v.iter().all(|x| x.is_finite()))
            .ok_or_else(|| "Invalid embedding".into())
    }

    async fn update(&self, url: &str, doc: Option<Document>) -> Result<(), String> {
        let id = u64::from_be_bytes(Sha256::digest(url)[..8].try_into().unwrap());
        let Some(doc) = doc else {
            let response = self
                .client
                .post(format!("{}/points/delete?wait=true", self.collection))
                .json(&json!({"points":[id]}))
                .send()
                .await
                .map_err(http)?;
            if response.status() != StatusCode::NOT_FOUND {
                response.error_for_status().map_err(http)?;
            }
            return Ok(());
        };
        let vector = self
            .embed(&format!("{}\n{}", doc.title, doc.snippet))
            .await?;
        let upsert = || {
            self.client
                .put(format!("{}/points?wait=true", self.collection))
                .json(&json!({"points":[{"id":id,"vector":vector,"payload":doc}]}))
                .send()
        };
        let mut response = upsert().await.map_err(http)?;
        if response.status() == StatusCode::NOT_FOUND {
            let created = self
                .client
                .put(&self.collection)
                .json(&json!({"vectors":{"size":vector.len(),"distance":"Cosine"}}))
                .send()
                .await
                .map_err(http)?;
            if created.status() != StatusCode::CONFLICT {
                created.error_for_status().map_err(http)?;
            }
            response = upsert().await.map_err(http)?;
        }
        response.error_for_status().map_err(http)?;
        Ok(())
    }

    async fn query(&self, text: &str) -> Result<Vec<Document>, String> {
        #[derive(Deserialize)]
        struct Point {
            payload: Document,
        }
        #[derive(Deserialize)]
        struct Results {
            points: Vec<Point>,
        }
        #[derive(Deserialize)]
        struct Response {
            result: Results,
        }
        let vector = self.embed(text).await?;
        let response = self
            .client
            .post(format!("{}/points/query", self.collection))
            .json(&json!({"query":vector,"limit":CANDIDATES,"with_payload":true}))
            .send()
            .await
            .map_err(http)?
            .error_for_status()
            .map_err(http)?
            .json::<Response>()
            .await
            .map_err(http)?;
        Ok(response
            .result
            .points
            .into_iter()
            .map(|point| point.payload)
            .collect())
    }
}

pub async fn sync(requested: &str, page: &CrawledPage, allowed: bool) -> Result<(), String> {
    let Some(store) = Vectors::configured()? else {
        return Ok(());
    };
    if requested != page.url {
        store.update(requested, None).await?;
    }
    let doc = allowed.then(|| Document {
        url: page.url.clone(),
        title: page
            .title
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect(),
        snippet: page
            .markdown
            .as_deref()
            .unwrap_or_default()
            .chars()
            .take(
                page.directives()
                    .max_snippet
                    .unwrap_or(SNIPPET_CHARS)
                    .min(SNIPPET_CHARS),
            )
            .collect(),
    });
    store.update(&page.url, doc).await
}

fn combine(
    db: &LocalIndex,
    query: &str,
    vectors: Result<Vec<Document>, String>,
    limit: usize,
) -> Result<Matches, String> {
    let lexical = db.search(query, CANDIDATES)?.into_iter().map(|h| Document {
        url: h.url,
        title: h.title,
        snippet: h.snippet,
    });
    let (semantic, warning) = match vectors {
        Ok(hits) => (hits, None),
        Err(e) => (vec![], Some(format!("Keyword results only. {e}"))),
    };
    let mut scores = BTreeMap::new();
    let mut add = |(rank, document): (usize, Document)| {
        let hit = scores.entry(document.url.clone()).or_insert(Ranked {
            document,
            score: 0.0,
        });
        hit.score += 1.0 / (61 + rank) as f64;
    };
    lexical.enumerate().for_each(&mut add);
    // A vector payload can predate a withdrawal or a stricter snippet policy.
    let mut rank = 0;
    for vector in semantic {
        if let Some(hit) = db.result_for_url(&vector.url)? {
            add((
                rank,
                Document {
                    url: hit.url,
                    title: hit.title,
                    snippet: hit.snippet,
                },
            ));
            rank += 1;
        }
    }
    let mut results: Vec<_> = scores.into_values().collect();
    results.sort_by(|a, b| b.score.total_cmp(&a.score));
    results.truncate(limit);
    Ok(Matches {
        ranking: if warning.is_some() {
            "keyword"
        } else {
            "qdrant_rrf"
        },
        results,
        warning,
        notice: UNTRUSTED,
    })
}

#[tool_router(router=vector_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Search indexed pages by meaning and keywords. Falls back to keywords if vectors are unavailable.",
        annotations(read_only_hint = true)
    )]
    async fn semantic_search(
        &self,
        Parameters(a): Parameters<Find>,
    ) -> Result<Json<Matches>, String> {
        if a.query.trim().is_empty() || a.query.len() > 16384 || !(1..=MAX_LIMIT).contains(&a.limit)
        {
            return Err("Provide a nonempty query up to 16384 bytes and a limit of 1 to 10".into());
        }
        let path = self.searcher.settings.search.local_index_path.clone();
        let local_only = match a.mode.as_str() {
            "" => self.searcher.is_local_only(),
            "local" | "local_only" => true,
            _ => return Err("semantic_search mode must be local or empty".into()),
        };
        if !matches!(a.timeout_ms, None | Some(1..=10_000)) {
            return Err("timeout_ms must be between 1 and 10000".into());
        }
        if offline_enabled() {
            let hits = offline::search(self, a).await?;
            self.remember(hits.results.iter().map(|h| h.document.url.clone()));
            return Ok(Json(hits));
        }
        if a.theme.is_some() {
            return Err("Requested vector scope is unavailable".into());
        }
        let vectors = if local_only || a.keywords_only {
            Err("Local vector generation not configured.".into())
        } else {
            match Vectors::configured() {
                Ok(Some(store)) => store.query(&a.query).await,
                Ok(None) => Err("Set XYZ_QDRANT_URL to enable semantic search".into()),
                Err(e) => Err(e),
            }
        };
        let mut hits = tokio::task::spawn_blocking(move || {
            let db = LocalIndex::open(Path::new(&path))?;
            combine(&db, &a.query, vectors, a.limit)
        })
        .await
        .map_err(|e| e.to_string())??;
        if a.keywords_only {
            hits.warning = None;
        }
        self.remember(hits.results.iter().map(|h| h.document.url.clone()));
        Ok(Json(hits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::localindex::Page;

    #[test]
    fn combines_lexical_and_semantic_results_and_excludes_removed_urls() {
        let dir = tempfile::tempdir().unwrap();
        let db = LocalIndex::open_for_write(dir.path()).unwrap();
        for (url, title) in [("a", "needle needle"), ("b", "needle"), ("c", "thread")] {
            db.add(&Page {
                url,
                title,
                body: title,
                lang: "",
                snippet: "",
            })
            .unwrap();
        }
        db.commit().unwrap();
        let db = LocalIndex::open(dir.path()).unwrap();
        let vectors = ["deleted", "c", "b"].map(|url| Document {
            url: url.to_string(),
            title: "thread".into(),
            snippet: "".into(),
        });
        let hits = combine(&db, "needle", Ok(vectors.to_vec()), 5).unwrap();
        assert_eq!(hits.results.len(), 3);
        assert_eq!(hits.results[0].document.url, "b");
        assert!(hits.results.iter().any(|h| h.document.url == "c"));
        let fallback = combine(&db, "needle", Err("offline".into()), 1).unwrap();
        assert!(fallback.warning.is_some());
        assert_eq!(fallback.results.len(), 1);
    }

    #[test]
    fn stale_vectors_cannot_restore_restricted_excerpts() {
        let dir = tempfile::tempdir().unwrap();
        let db = LocalIndex::open_for_write(dir.path()).unwrap();
        let url = "https://example.com";
        let page = Page {
            url,
            title: "Guide",
            body: "日本語の本文",
            lang: "ja",
            snippet: "",
        };
        for (policy, expected) in [("max-snippet: 3", "日本語"), ("nosnippet", "")] {
            db.add_with_directives(
                &page,
                None,
                crate::crawl::header_directives(policy, crate::crawl::WEB_AGENT),
            )
            .unwrap();
            db.commit().unwrap();
            let stale = Document {
                url: url.into(),
                title: "Old".into(),
                snippet: "stale".into(),
            };
            let hits = combine(&db, "absent", Ok(vec![stale]), 5).unwrap();
            assert_eq!(hits.results[0].document.snippet, expected);
        }
    }

    #[tokio::test]
    async fn embeds_upserts_queries_and_removes_a_page() {
        use axum::{
            Json, Router,
            routing::{post, put},
        };
        use serde_json::Value;
        let point = Arc::new(Mutex::new(Value::Null));
        let saved = point.clone();
        let lookup = point.clone();
        let app = Router::new()
            .route(
                "/v1/embeddings",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["model"], "local");
                    Json(json!({"data":[{"embedding":[1.0,0.0]}]}))
                }),
            )
            .route(
                "/points",
                put(move |Json(body): Json<Value>| async move {
                    assert_eq!(body["points"][0]["vector"], json!([1.0, 0.0]));
                    *saved.lock().unwrap() = body["points"][0].clone();
                }),
            )
            .route(
                "/points/query",
                post(move |Json(body): Json<Value>| async move {
                    assert_eq!(body["query"], json!([1.0, 0.0]));
                    let p = lookup.lock().unwrap().clone();
                    Json(json!({"result":{"points":[p]}}))
                }),
            )
            .route(
                "/points/delete",
                post(move |Json(body): Json<Value>| async move {
                    assert_eq!(body["points"][0], point.lock().unwrap()["id"]);
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let store = Vectors {
            client: Client::new(),
            collection: base.clone(),
            embeddings: format!("{base}/v1/embeddings"),
            model: "local".into(),
        };
        let url = "https://example.org/";
        store
            .update(
                url,
                Some(Document {
                    url: url.into(),
                    title: "Guide".into(),
                    snippet: "rust".into(),
                }),
            )
            .await
            .unwrap();
        assert_eq!(store.query("guide").await.unwrap()[0].url, url);
        store.update(url, None).await.unwrap();
        task.abort();
    }
}
