// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
mod access;
pub(crate) mod dashboard;
mod generation;
use crate::web::{AppState, crawl_api::CrawledPage};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Html,
    routing::get,
};
pub(super) use generation::Pending;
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
#[serde(deny_unknown_fields)]
pub(super) struct Theme {
    #[serde(
        default,
        deserialize_with = "access::provided",
        skip_serializing_if = "Option::is_none"
    )]
    access: Option<access::Access>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    name: String,
    pub(super) seeds: Vec<String>,
    pub(super) keywords: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) restrict_css: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) stop_when: Option<coverage::StopWhen>,
    #[serde(default)]
    pub(super) include_feeds: bool,
    #[serde(default)]
    pub(super) include_sitemaps: bool,
    pub(super) max_pages: usize,
    max_depth: usize,
    per_host: usize,
    #[serde(default)]
    interval_hours: u32,
}
pub(super) fn host(u: &str) -> String {
    url::Url::parse(u)
        .ok()
        .and_then(|v| v.host_str().map(|h| h.trim_end_matches('.').to_lowercase()))
        .unwrap_or_default()
}
impl Theme {
    fn validate(&mut self) -> Result<(), String> {
        path(&self.name)?;
        if let Some(access) = &mut self.access {
            access.validate()?;
        }
        if let Some(goal) = &mut self.stop_when {
            goal.validate(self.max_pages)?;
        }
        if self.restrict_css.as_ref().is_some_and(|css| {
            css.is_empty() || css.len() > 512 || scraper::Selector::parse(css).is_err()
        }) {
            return Err("invalid link scope selector".into());
        }
        for word in self.keywords.iter_mut().chain(self.exclude.iter_mut()) {
            *word = word.trim().to_lowercase()
        }
        for domain in &mut self.exclude {
            *domain = url::Host::parse(domain.trim_end_matches('.'))
                .map_err(|_| "invalid excluded host")?
                .to_string();
        }
        if self.seeds.is_empty()
            || self.seeds.len() > self.max_pages
            || self.keywords.is_empty()
            || self.keywords.len() > 50
            || self.exclude.len() > 64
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
        self.admit_reserved(url, seen, 0)
    }
    pub(super) fn admit_reserved(&self, url: &str, seen: &BTreeSet<String>, held: usize) -> bool {
        let name = host(url);
        !self.excludes(url)
            && seen.iter().filter(|u| host(u) == name).count() + held < self.per_host
    }
    pub(super) fn excludes(&self, url: &str) -> bool {
        !self.allowed_origin(url) || self.excluded_host(url)
    }
    pub(super) fn excluded_host(&self, url: &str) -> bool {
        let name = host(url);
        self.exclude
            .iter()
            .any(|h| name == *h || name.ends_with(&format!(".{h}")))
    }
    pub(super) fn matches(&self, page: &CrawledPage) -> bool {
        self.matches_text(page, page.markdown.as_deref().unwrap_or(""))
    }
    pub(super) fn matches_text(&self, page: &CrawledPage, body: &str) -> bool {
        let text = format!("{} {}", page.title.as_deref().unwrap_or(""), body).to_lowercase();
        self.keywords.iter().any(|key| text.contains(key))
    }
    pub(super) fn update(
        &self,
        requested: &str,
        page: &CrawledPage,
        allowed: bool,
    ) -> Result<(), String> {
        let base = path(&self.name)?;
        let idx = LocalIndex::open_for_write(&base.join("index"))?;
        update_index(&idx, requested, page, allowed)?;
        self.record([(requested, page, allowed)])
    }
    fn record<'a>(
        &self,
        changes: impl IntoIterator<Item = (&'a str, &'a CrawledPage, bool)>,
    ) -> Result<(), String> {
        if self.interval_hours > 0 {
            let base = path(&self.name)?;
            let mut history = crate::crawler::metadata::UrlMetaStore::load(&base).map_err(err)?;
            for (requested, page, allowed) in changes {
                if !allowed || requested != page.url {
                    history.remove(requested);
                }
                if allowed {
                    let policy = crate::crawler::adaptive::AdaptivePolicy {
                        default_interval_secs: u64::from(self.interval_hours) * 3600,
                        ..Default::default()
                    };
                    history.record_check(
                        &page.url,
                        Utc::now().timestamp() as u64,
                        crate::crawl::content_fingerprint(page.markdown.as_deref().unwrap_or("")),
                        None,
                        None,
                        false,
                        None,
                        &policy,
                    );
                } else {
                    history.remove(&page.url);
                }
            }
            history.save(&base).map_err(err)?;
        }
        Ok(())
    }
    pub(super) fn history(&self) -> Result<Option<crate::crawler::metadata::UrlMetaStore>, String> {
        if self.interval_hours == 0 {
            return Ok(None);
        }
        crate::crawler::metadata::UrlMetaStore::load(&path(&self.name)?)
            .map(Some)
            .map_err(err)
    }
    fn run(self, server: &McpServer) -> Result<Json<Progress>, String> {
        self.run_selected(server, Vec::new())
    }
    fn run_selected(self, server: &McpServer, urls: Vec<String>) -> Result<Json<Progress>, String> {
        let base = path(&self.name)?;
        let _guard = lock(&base)?;
        self.manager(server)?;
        let seeds = self.selected(urls)?;
        if let Ok(id) = fs::read_to_string(base.join("latest")) {
            if let Ok(p) = status(&id) {
                if matches!(p.status, Phase::Running | Phase::Queued) {
                    if server.owned_job(&id).is_ok() {
                        return Ok(Json(p));
                    }
                    return Err("theme already running".into());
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
        let mut job = Checkpoint::create(seeds, walk)?;
        job.progress.exploration = Some(coverage::Report::new(self.stop_when.as_ref()));
        if self.isolated() {
            job.progress.generation = self.active()?;
        }
        job.theme = Some(self);
        let folder = dir(&job.progress.job_id)?;
        fs::create_dir_all(&folder).map_err(err)?;
        job.start(server, lock(&folder)?)
    }
    /// Called under the same theme lock for new, scheduled and resumed jobs,
    /// before spawning the worker. Never leave a running job untracked.
    pub(super) fn set_latest(&self, id: &str) -> Result<(), String> {
        use std::io::Write;
        let base = path(&self.name)?;
        let mut file = tempfile::NamedTempFile::new_in(&base).map_err(err)?;
        file.write_all(id.as_bytes()).map_err(err)?;
        file.persist(base.join("latest")).map_err(err)?;
        Ok(())
    }
}
/// A withdrawal or excerpt limit applies to every existing copy. Do not admit
/// new URLs into other themes, including URLs learned through a redirect.
pub(super) fn restrict_existing(
    active: Option<&Theme>,
    requested: &str,
    page: &CrawledPage,
    allowed: bool,
    operator: bool,
) -> Result<(), String> {
    for theme in all() {
        if active.is_some_and(|current| current.name == theme.name) {
            continue;
        }
        if theme.isolated() {
            if operator {
                theme.withdraw_existing(requested, &page.url)?;
            }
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
/// Frozen vector scopes query the shared index. An isolated theme by that
/// name must never silently select shared vector or keyword results.
pub(in crate::mcp) fn permits_vector_scope(name: &str) -> bool {
    let Ok(base) = path(name) else {
        return true;
    };
    match base.join("theme.json").try_exists() {
        Ok(false) => true,
        Ok(true) => read(name).is_ok_and(|theme| !theme.isolated()),
        Err(_) => false,
    }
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
    /// Optional starting URLs within an isolated theme's origins and budgets.
    #[serde(default)]
    urls: Vec<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Find {
    name: String,
    query: String,
}
#[derive(Serialize, JsonSchema)]
struct Matches {
    #[serde(skip_serializing_if = "Option::is_none")]
    generation: Option<String>,
    results: Vec<Value>,
}
fn find(args: Find, owner: &str) -> Result<Matches, String> {
    let theme = Theme::lookup(&args.name, owner)?;
    theme.find(owner, &args.query)
}
fn search_index(path: &Path, query: &str, generation: Option<String>) -> Result<Matches, String> {
    let db = LocalIndex::open(path)?;
    let results = db
        .search(query, 10)?
        .into_iter()
        .map(|h| json!({"url":h.url,"title":h.title,"snippet":h.snippet}))
        .collect();
    Ok(Matches {
        generation,
        results,
    })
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
        Theme::lookup(&t.name, &self.owner)?.run_selected(self, t.urls)
    }
    #[tool(
        description = "Search a local theme index by name.",
        annotations(read_only_hint = true)
    )]
    async fn search_theme(&self, Parameters(a): Parameters<Find>) -> Result<Json<Matches>, String> {
        if !self.trusted_session {
            return Err("theme access requires authentication".into());
        }
        let owner = self.owner.clone();
        let hits = tokio::task::spawn_blocking(move || find(a, &owner))
            .await
            .map_err(err)??;
        // A theme read grant is revocable and never confers fetch access.
        if hits.generation.is_none() {
            self.remember(
                hits.results
                    .iter()
                    .filter_map(|h| h["url"].as_str().map(str::to_owned)),
            );
        }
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
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Save { theme: Box<Theme> },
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
        Action::Save { mut theme } => tokio::task::spawn_blocking(move || {
            theme.persist()?;
            Ok::<_, String>(json!(theme))
        })
        .await
        .map_err(|e| bad(err(e)))?
        .map_err(bad)?,
        Action::Run { name } => json!(
            read(&name)
                .map_err(bad)?
                .run(&McpServer::new(s.searcher).map_err(bad)?)
                .map_err(bad)?
                .0
        ),
        Action::Search { name, query } => json!(
            tokio::task::spawn_blocking(move || find(Find { name, query }, ""))
                .await
                .map_err(|e| bad(err(e)))?
                .map_err(bad)?
        ),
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

#[cfg(test)]
mod tests;
