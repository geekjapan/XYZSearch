// SPDX-License-Identifier: AGPL-3.0-or-later
//! The scope is independent of worker health and applies to both rankings.
use super::*;
use std::{collections::HashSet, path::PathBuf, process::Stdio, sync::OnceLock};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

const NO_SCOPE: &str = "Requested vector scope is unavailable";
const UNAVAILABLE: &str = "Local vector worker unavailable.";
const BAD_REPLY: &str = "Invalid local vector response.";
const TIMEOUT: &str = "Local vector deadline exceeded.";
const MAX_SCOPE: u64 = 32 << 20;
const MAX_REPLY: u64 = 2 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    theme: String,
    agents: HashSet<String>,
    #[serde(deserialize_with = "scope_urls")]
    urls: Arc<HashSet<String>>,
    #[serde(skip)]
    digest: String,
}

fn scope_urls<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Arc<HashSet<String>>, D::Error> {
    HashSet::deserialize(input).map(Arc::new)
}

impl Scope {
    fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        let mut scope: Self = serde_json::from_slice(bytes).map_err(|_| NO_SCOPE)?;
        if scope.theme.trim().is_empty()
            || scope.theme.len() > 256
            || scope.urls.is_empty()
            || scope.urls.len() > 100_000
            || scope
                .urls
                .iter()
                .any(|url| url.is_empty() || url.len() > 8192)
        {
            return Err(NO_SCOPE);
        }
        scope.digest = crate::engine::util::hex_encode(&Sha256::digest(bytes));
        Ok(scope)
    }

    fn authorize(&self, owner: &str, theme: Option<&str>) -> Result<(), &'static str> {
        if theme.is_some_and(|name| name != self.theme)
            || !owner.is_empty() && !self.agents.contains(owner)
            || !crate::mcp::jobs::themes::permits_vector_scope(&self.theme)
        {
            return Err(NO_SCOPE);
        }
        Ok(())
    }

    fn configured() -> Result<&'static Self, &'static str> {
        // Operator configuration is immutable for the lifetime of the process.
        static SCOPE: OnceLock<Result<Scope, &'static str>> = OnceLock::new();
        SCOPE
            .get_or_init(|| {
                use std::io::Read;
                let path = std::env::var_os("XYZ_VECTOR_SCOPE").ok_or(NO_SCOPE)?;
                let file = std::fs::File::open(path).map_err(|_| NO_SCOPE)?;
                if !file
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= MAX_SCOPE)
                {
                    return Err(NO_SCOPE);
                }
                let mut bytes = Vec::new();
                file.take(MAX_SCOPE + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| NO_SCOPE)?;
                if bytes.len() as u64 > MAX_SCOPE {
                    return Err(NO_SCOPE);
                }
                Self::parse(&bytes)
            })
            .as_ref()
            .map_err(|e| *e)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorHit {
    url: String,
    lang: String,
    hash: u64,
    fingerprint: u64,
    similarity: f64,
}

/// One persistent, isolated interpreter per process. Never pass a search term
/// on argv, or give the worker credentials inherited by the Rust server.
struct Worker {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Worker {
    fn start(scope: &Scope, model: &str) -> Result<Self, &'static str> {
        let path = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .ok_or(UNAVAILABLE)
        };
        let python = path("XYZ_VECTOR_PYTHON")?;
        let files = path("XYZ_VECTOR_MODELS")?;
        let generation = path("XYZ_VECTOR_GENERATION")?;
        if !matches!(model, "e5" | "bge")
            || !files.join(model).join("model.onnx").is_file()
            || !files.join(model).join("tokenizer.json").is_file()
        {
            return Err("Missing local embedding model.");
        }
        if !generation.join("manifest.json").is_file() {
            return Err("Missing local vector generation.");
        }
        let mut child = Command::new(python)
            .env_clear()
            .env("OPENBLAS_NUM_THREADS", "1")
            .env("HF_HUB_OFFLINE", "1")
            .env("TOKENIZERS_PARALLELISM", "false")
            .env("OMP_NUM_THREADS", "4")
            .args([
                "-I",
                "-X",
                "utf8",
                "-u",
                "-c",
                include_str!("onnx_worker.py"),
                "--model",
                model,
                "--models",
            ])
            .arg(files)
            .arg("--generation")
            .arg(generation)
            .args(["--scope-hash", &scope.digest])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        let input = child.stdin.take().ok_or(UNAVAILABLE)?;
        let output = BufReader::new(child.stdout.take().ok_or(UNAVAILABLE)?);
        Ok(Self {
            _child: child,
            input,
            output,
        })
    }

    async fn exchange(&mut self, query: &str) -> Result<Vec<VectorHit>, &'static str> {
        let mut request = serde_json::to_vec(query).map_err(|_| BAD_REPLY)?;
        request.push(b'\n');
        self.input
            .write_all(&request)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let mut bytes = Vec::new();
        (&mut self.output)
            .take(MAX_REPLY)
            .read_until(b'\n', &mut bytes)
            .await
            .map_err(|_| UNAVAILABLE)?;
        if bytes.last() != Some(&b'\n') {
            return Err(UNAVAILABLE);
        }
        let hits: Vec<VectorHit> = serde_json::from_slice(&bytes).map_err(|_| BAD_REPLY)?;
        let mut urls = HashSet::new();
        if hits.is_empty() {
            return Err("Local vector generation is empty.");
        }
        if hits.len() > CANDIDATES
            || hits.iter().any(|h| {
                !urls.insert(&h.url)
                    || h.url.len() > 8192
                    || !(-1.001..=1.001).contains(&h.similarity)
            })
        {
            return Err(BAD_REPLY);
        }
        Ok(hits)
    }

    async fn query(
        scope: &Scope,
        model: &str,
        query: &str,
        budget: u64,
    ) -> Result<Vec<VectorHit>, &'static str> {
        static SLOT: tokio::sync::Mutex<Option<Worker>> = tokio::sync::Mutex::const_new(None);
        tokio::time::timeout(Duration::from_millis(budget), async {
            let mut slot = SLOT.lock().await;
            // Cancellation drops the in-flight child. Its unfinished response
            // can never become the next caller's answer.
            let mut worker = match slot.take() {
                Some(worker) => worker,
                None => Self::start(scope, model)?,
            };
            let rows = worker.exchange(query).await?;
            *slot = Some(worker);
            Ok(rows)
        })
        .await
        .map_err(|_| TIMEOUT)?
    }
}

fn fuse(
    db: &LocalIndex,
    scope: &Scope,
    lexical: &[String],
    vectors: Result<Vec<VectorHit>, &'static str>,
    model: &str,
    limit: usize,
) -> Result<Matches, String> {
    let mut scores = BTreeMap::new();
    let mut add = |rank: usize, hit: crate::localindex::Hit, first: bool| {
        let row = scores.entry(hit.url.clone()).or_insert(Ranked {
            document: Document {
                url: hit.url,
                title: hit.title,
                snippet: hit.snippet,
            },
            score: 0.0,
        });
        // Keep the first current keyword hit above any two RRF contributions.
        row.score += if first {
            2.0 / 61.0
        } else {
            1.0 / (61 + rank) as f64
        };
    };
    let mut keywords = 0;
    for url in lexical.iter().filter(|url| scope.urls.contains(*url)) {
        if let Some(hit) = db.result_for_url(url)? {
            add(keywords, hit, keywords == 0);
            keywords += 1;
            if keywords == CANDIDATES {
                break;
            }
        }
    }
    let mut warning = None;
    let mut ranking = "keyword";
    match vectors {
        Err(reason) => warning = Some(format!("Keyword results only. {reason}")),
        Ok(hits) if !hits.is_empty() => {
            let mut dense = 0;
            for candidate in hits {
                if !scope.urls.contains(&candidate.url) {
                    continue;
                }
                let Some(hit) = db.live_vector_hit(
                    &candidate.url,
                    &candidate.lang,
                    candidate.hash,
                    candidate.fingerprint,
                )?
                else {
                    continue;
                };
                ranking = if model == "e5" { "e5_rrf" } else { "bge_rrf" };
                if dense == 0
                    && keywords == 0
                    && candidate.similarity < if model == "e5" { 0.84 } else { 0.50 }
                {
                    break;
                }
                add(dense, hit, false);
                dense += 1;
            }
            if ranking == "keyword" {
                warning = Some("Keyword results only. Local vectors are stale.".into());
            }
        }
        Ok(_) => {}
    }
    let mut results: Vec<_> = scores.into_values().collect();
    results.sort_by(|a, b| b.score.total_cmp(&a.score));
    results.truncate(limit);
    Ok(Matches {
        results,
        warning,
        ranking,
        notice: UNTRUSTED,
    })
}

pub(super) async fn search(server: &McpServer, a: Find) -> Result<Matches, String> {
    let scope = tokio::task::spawn_blocking(Scope::configured)
        .await
        .map_err(|_| NO_SCOPE)??;
    scope.authorize(&server.owner, a.theme.as_deref())?;
    let model = std::env::var("XYZ_VECTOR_MODEL").unwrap_or_default();
    let args: SearchArgs = serde_json::from_value(json!({
        "query":a.query,"mode":"local","language":a.language,
    }))
    .map_err(|_| "Invalid keyword arguments")?;
    let (request, _) = server.build_request(args)?;
    let dense = async {
        if a.keywords_only {
            Ok(Vec::new())
        } else {
            Worker::query(scope, &model, &a.query, a.timeout_ms.unwrap_or(5000)).await
        }
    };
    let (response, vectors) = tokio::join!(
        server
            .searcher
            .search_scoped_local(request, scope.urls.clone()),
        dense
    );
    if let Some(error) = response.error {
        return Err(error);
    }
    let urls = response
        .results
        .into_iter()
        .map(|r| r.url)
        .collect::<Vec<_>>();
    let path = server.searcher.settings.search.local_index_path.clone();
    tokio::task::spawn_blocking(move || {
        let db = LocalIndex::open(Path::new(&path))?;
        fuse(&db, scope, &urls, vectors, &model, a.limit)
    })
    .await
    .map_err(|_| "Local retrieval unavailable")?
}

#[cfg(test)]
#[path = "offline_tests.rs"]
mod tests;
