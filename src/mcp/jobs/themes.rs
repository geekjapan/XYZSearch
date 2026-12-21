// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::web::{AppState, crawl_api::CrawledPage};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Html,
    routing::get,
};
use serde_json::json;

fn root() -> PathBuf {
    PathBuf::from(std::env::var_os("XYZ_JOB_DIR").unwrap_or_else(|| ".xyz-jobs".into()))
        .join("themes")
}
fn path(name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || name.len() > 80
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid theme name".into());
    }
    Ok(root().join(name))
}
#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Theme {
    name: String,
    seeds: Vec<String>,
    pub(super) keywords: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    max_pages: usize,
    max_depth: usize,
    per_host: usize,
    #[serde(default)]
    interval_hours: u32,
}
fn host(u: &str) -> String {
    url::Url::parse(u)
        .ok()
        .and_then(|v| v.host_str().map(|h| h.trim_end_matches('.').to_lowercase()))
        .unwrap_or_default()
}
impl Theme {
    fn validate(&mut self) -> Result<(), String> {
        path(&self.name)?;
        for word in self.keywords.iter_mut().chain(self.exclude.iter_mut()) {
            *word = word.trim().to_lowercase()
        }
        if self.seeds.is_empty()
            || self.seeds.len() > self.max_pages
            || self.keywords.is_empty()
            || self.keywords.len() > 50
            || self
                .keywords
                .iter()
                .chain(&self.exclude)
                .any(|s| s.is_empty() || s.len() > 256)
            || self.per_host == 0
            || self.max_pages > 100
            || self.max_depth > 5
        {
            return Err("invalid topic, depth or page limit".into());
        }
        let mut seen = BTreeSet::new();
        for seed in &self.seeds {
            if !valid_url(seed) || !self.admit(seed, &seen) {
                return Err("invalid or excluded seed".into());
            }
            seen.insert(seed.clone());
        }
        Ok(())
    }
    pub(super) fn admit(&self, url: &str, seen: &BTreeSet<String>) -> bool {
        let name = host(url);
        !self
            .exclude
            .iter()
            .any(|h| name == *h || name.ends_with(&format!(".{h}")))
            && seen.iter().filter(|u| host(u) == name).count() < self.per_host
    }
    pub(super) fn matches(&self, page: &CrawledPage) -> bool {
        let text = format!(
            "{} {}",
            page.title.as_deref().unwrap_or(""),
            page.markdown.as_deref().unwrap_or("")
        )
        .to_lowercase();
        self.keywords.iter().any(|key| text.contains(key))
    }
    pub(super) fn update(
        &self,
        requested: &str,
        page: &CrawledPage,
        allowed: bool,
    ) -> Result<(), String> {
        let idx = LocalIndex::open_for_write(&path(&self.name)?.join("index"))?;
        update_index(&idx, requested, page, allowed)
    }
    fn run(self, server: &McpServer) -> Result<Json<Progress>, String> {
        let base = path(&self.name)?;
        let _guard = lock(&base)?;
        if let Ok(id) = fs::read_to_string(base.join("latest")) {
            if let Ok(p) = status(&id) {
                if matches!(p.status, Phase::Running | Phase::Queued) {
                    return Ok(Json(p));
                }
            }
        }
        let walk = Walk {
            max_depth: self.max_depth,
            max_pages: self.max_pages,
            index: true,
            notify: false,
            include_paths: vec![],
            url: String::new(),
        };
        let mut job = Checkpoint::create(self.seeds.clone(), walk)?;
        job.theme = Some(self);
        let folder = dir(&job.progress.job_id)?;
        fs::create_dir_all(&folder).map_err(err)?;
        let progress = job.start(server, lock(&folder)?)?;
        fs::write(base.join("latest"), &progress.0.job_id).map_err(err)?;
        Ok(progress)
    }
}
/// A withdrawal or excerpt limit applies to every existing copy. Do not admit
/// new URLs into other themes, including URLs learned through a redirect.
pub(super) fn restrict_existing(
    active: Option<&Theme>,
    requested: &str,
    page: &CrawledPage,
    allowed: bool,
) -> Result<(), String> {
    for theme in all() {
        if active.is_some_and(|current| current.name == theme.name) {
            continue;
        }
        let dir = path(&theme.name)?.join("index");
        if !dir.join("meta.json").is_file() {
            continue;
        }
        let index = LocalIndex::open_for_write(&dir)?;
        let present = index.has_url(&page.url);
        if present || (requested != page.url && index.has_url(requested)) {
            update_index(
                &index,
                requested,
                page,
                allowed && present && theme.matches(page),
            )?;
        }
    }
    Ok(())
}
fn read(name: &str) -> Result<Theme, String> {
    let mut t: Theme =
        serde_json::from_reader(File::open(path(name)?.join("theme.json")).map_err(err)?)
            .map_err(err)?;
    t.validate()?;
    Ok(t)
}
fn all() -> Vec<Theme> {
    fs::read_dir(root())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|d| read(&d.file_name().to_string_lossy()).ok())
        .collect()
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Topic {
    name: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Find {
    name: String,
    query: String,
}
#[derive(Serialize, JsonSchema)]
struct Matches {
    results: Vec<Value>,
}
fn find(args: Find) -> Result<Matches, String> {
    let db = LocalIndex::open(&path(&args.name)?.join("index"))?;
    let results = db
        .search(&args.query, 10)?
        .into_iter()
        .map(|h| json!({"url":h.url,"title":h.title,"snippet":h.snippet}))
        .collect();
    Ok(Matches { results })
}
#[tool_router(router=theme_router,vis="pub(in crate::mcp)")]
impl McpServer {
    #[tool(
        description = "Start or check a named theme crawl with indexing and related external links."
    )]
    async fn crawl_theme(
        &self,
        Parameters(t): Parameters<Topic>,
    ) -> Result<Json<Progress>, String> {
        permission(true)?;
        read(&t.name)?.run(self)
    }
    #[tool(
        description = "Search a local theme index by name.",
        annotations(read_only_hint = true)
    )]
    async fn search_theme(&self, Parameters(a): Parameters<Find>) -> Result<Json<Matches>, String> {
        let hits = tokio::task::spawn_blocking(move || find(a))
            .await
            .map_err(err)??;
        self.remember(
            hits.results
                .iter()
                .filter_map(|h| h["url"].as_str().map(str::to_owned)),
        );
        Ok(Json(hits))
    }
}
type Response = Result<axum::Json<Value>, (StatusCode, String)>;
fn auth(s: &AppState, h: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let key = &s.settings().mcp.auth_token;
    if key.is_empty()
        || !h
            .get("authorization")
            .and_then(|x| x.to_str().ok())
            .is_some_and(|x| crate::web::mcp_http::token_matches(x, key))
    {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Set mcp.auth_token and send Bearer token".into(),
        ));
    }
    Ok(())
}
fn bad(s: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, s)
}
async fn list(State(s): State<AppState>, h: HeaderMap) -> Response {
    auth(&s, &h)?;
    let items = all()
        .into_iter()
        .map(|t| {
            let progress = fs::read_to_string(path(&t.name).unwrap().join("latest"))
                .ok()
                .and_then(|id| status(&id).ok());
            json!({"theme":t,"progress":progress})
        })
        .collect::<Vec<_>>();
    Ok(axum::Json(json!(items)))
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Save { theme: Theme },
    Run { name: String },
    Search { name: String, query: String },
}
async fn action(
    State(s): State<AppState>,
    h: HeaderMap,
    axum::Json(a): axum::Json<Action>,
) -> Response {
    auth(&s, &h)?;
    let result = match a {
        Action::Save { mut theme } => {
            theme.validate().map_err(bad)?;
            let folder = path(&theme.name).map_err(bad)?;
            fs::create_dir_all(&folder).map_err(|e| bad(err(e)))?;
            save(&folder.join("theme.json"), &theme).map_err(bad)?;
            json!(theme)
        }
        Action::Run { name } => json!(
            read(&name)
                .map_err(bad)?
                .run(&McpServer::new(s.searcher).map_err(bad)?)
                .map_err(bad)?
                .0
        ),
        Action::Search { name, query } => json!(find(Find { name, query }).map_err(bad)?),
    };
    Ok(axum::Json(result))
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/themes",
            get(|| async { Html(include_str!("../../../templates/themes.html")) }),
        )
        .route("/api/v1/themes", get(list).post(action))
}
fn due(hours: u32, age: Option<std::time::Duration>) -> bool {
    hours > 0 && age.is_none_or(|a| a.as_secs() >= u64::from(hours) * 3600)
}

#[test]
fn theme_refresh_respects_the_hourly_interval() {
    use std::time::Duration;
    assert!(!due(0, None));
    assert!(due(1, None));
    assert!(!due(1, Some(Duration::from_secs(3599))));
    assert!(due(1, Some(Duration::from_secs(3600))));
    assert!(!due(2, Some(Duration::from_secs(3600))));
}

pub fn schedule(s: &AppState) {
    if permission(true).is_err() || s.settings().mcp.auth_token.is_empty() {
        return;
    }
    let Ok(server) = McpServer::new(s.searcher.clone()) else {
        return;
    };
    tokio::spawn(async move {
        loop {
            for t in all() {
                if t.interval_hours == 0 {
                    continue;
                }
                let age = fs::metadata(path(&t.name).unwrap().join("latest"))
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|m| m.elapsed().ok());
                if due(t.interval_hours, age) {
                    if let Err(e) = t.run(&server) {
                        tracing::warn!(%e,"scheduled theme crawl failed")
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}
