// SPDX-License-Identifier: AGPL-3.0-or-later
//! One atomic checkpoint per monitor, shared by stdio and the HTTP scheduler.
use super::*;
use crate::web::AppState;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::PathBuf,
    time::Duration,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Create {
    /// One to ten public URLs.
    urls: Vec<String>,
    /// 0 for manual checks. Scheduled checks run under xyzsearch serve.
    #[serde(default)]
    interval_seconds: u64,
    /// Public endpoint. Omit and set notify=true to use the administrator's hook.
    webhook_url: Option<String>,
    #[serde(default)]
    notify: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Id {
    monitor_id: String,
}

#[derive(Serialize, Deserialize)]
enum Hook {
    Public(String),
    Configured,
    Off,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
struct Summary {
    monitor_id: String,
    urls: Vec<String>,
    active: bool,
    interval_seconds: u64,
    last_checked: Option<i64>,
    next_check: Option<i64>,
    status: Status,
    failed_urls: Vec<String>,
    /// A fresh manual check is required before automatic checks can resume.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    paused_urls: Vec<String>,
    pending_notifications: usize,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum Status {
    Created,
    Baseline,
    Unchanged,
    Changed,
    Incomplete,
    Stopped,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
struct Snapshot {
    digest: String,
    excerpt: String,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Added,
    Changed,
    Removed,
}

#[derive(Serialize, Deserialize, JsonSchema, Clone)]
struct Event {
    event_id: String,
    monitor_id: String,
    checked_at: i64,
    url: String,
    kind: Kind,
    before: Option<Snapshot>,
    after: Option<Snapshot>,
    pending: bool,
}

#[derive(Serialize, Deserialize)]
struct Monitor {
    owner: String,
    summary: Summary,
    hook: Hook,
    // Absent key means never read. A null value is a confirmed 404 or 410.
    pages: BTreeMap<String, Option<Snapshot>>,
    changes: VecDeque<Event>,
}

#[derive(Serialize, JsonSchema)]
struct Monitors {
    monitors: Vec<Summary>,
}

#[derive(Serialize, JsonSchema)]
struct History {
    monitor: Summary,
    changes: VecDeque<Event>,
    note: String,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn random_id() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| "cannot generate id")?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

fn public(url: &str) -> bool {
    url.len() <= 2048
        && url::Url::parse(url).is_ok_and(|u| {
            crate::fetch::is_fetchable(&u) && u.username().is_empty() && u.password().is_none()
        })
}

fn configured_hook() -> Option<String> {
    std::env::var("XYZ_WEBHOOK_URL")
        .ok()
        .filter(|s| !s.is_empty())
}

fn root() -> PathBuf {
    PathBuf::from(std::env::var_os("XYZ_JOB_DIR").unwrap_or_else(|| ".xyz-jobs".into()))
        .join("monitors")
}

fn load(id: &str) -> Result<Monitor, String> {
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid monitor id".into());
    }
    let file = File::open(root().join(id).join("state")).map_err(|_| "unknown monitor")?;
    if file.metadata().map_err(|_| "cannot open monitor")?.len() > 2_000_000 {
        return Err("monitor too large".into());
    }
    let state: Monitor =
        serde_json::from_reader(std::io::BufReader::new(file)).map_err(|_| "invalid monitor")?;
    if state.summary.monitor_id != id {
        return Err("monitor id mismatch".into());
    }
    Ok(state)
}

fn monitors() -> impl Iterator<Item = Monitor> {
    fs::read_dir(root())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| load(entry.file_name().to_str()?).ok())
}

impl Monitor {
    fn save(&self) -> Result<(), String> {
        let dir = root().join(&self.summary.monitor_id);
        let mut tmp =
            tempfile::NamedTempFile::new_in(&dir).map_err(|_| "cannot create monitor state")?;
        {
            use std::io::Write;
            let mut writer = std::io::BufWriter::new(&mut tmp);
            serde_json::to_writer(&mut writer, self).map_err(|_| "cannot write monitor state")?;
            writer.flush().map_err(|_| "cannot flush monitor state")?;
        }
        tmp.persist(dir.join("state"))
            .map_err(|_| "cannot save monitor state")?;
        Ok(())
    }

    fn lock(server: &McpServer, id: &str) -> Result<(Self, File), String> {
        server.owned_monitor(id)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root().join(id).join("lock"))
            .map_err(|_| "cannot open monitor lock")?;
        file.try_lock().map_err(|_| "monitor busy")?;
        Ok((server.owned_monitor(id)?, file))
    }
}

impl McpServer {
    fn owned_monitor(&self, id: &str) -> Result<Monitor, String> {
        let state = load(id)?;
        if state.owner != self.owner {
            return Err("unknown monitor".into());
        }
        Ok(state)
    }

    fn monitor_access(&self) -> Result<(), String> {
        if !self.direct {
            return Err("monitor requires direct fetch permission".into());
        }
        Ok(())
    }
}

#[tool_router(router=monitor_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Watch public URLs for content changes. Use monitor_check to establish a baseline. Delivery is opt-in."
    )]
    async fn monitor_create(
        &self,
        Parameters(args): Parameters<Create>,
    ) -> Result<Json<Summary>, String> {
        self.monitor_access()?;
        if !(1..=10).contains(&args.urls.len()) || !args.urls.iter().all(|url| public(url)) {
            return Err("supply 1-10 public HTTP(S) URLs without credentials".into());
        }
        if args.interval_seconds != 0 && !(60..=2_592_000).contains(&args.interval_seconds) {
            return Err("interval_seconds must be 0 or 60-2592000".into());
        }
        if args.interval_seconds != 0 && !self.tool_router.has_route("monitor_check") {
            return Err("scheduled monitoring requires monitor_check".into());
        }
        let hook = match args.webhook_url {
            Some(url) if public(&url) => Hook::Public(url),
            Some(_) => return Err("expected a public webhook URL".into()),
            None if args.notify && configured_hook().is_some() => Hook::Configured,
            None if args.notify => {
                return Err("configure XYZ_WEBHOOK_URL or supply webhook_url".into());
            }
            None => Hook::Off,
        };
        let mut urls = args.urls;
        urls.sort();
        urls.dedup();
        let monitor = Monitor {
            owner: self.owner.clone(),
            hook,
            pages: BTreeMap::new(),
            changes: VecDeque::new(),
            summary: Summary {
                monitor_id: random_id()?,
                urls,
                active: true,
                interval_seconds: args.interval_seconds,
                last_checked: None,
                next_check: (args.interval_seconds > 0).then(now),
                status: Status::Created,
                failed_urls: vec![],
                paused_urls: vec![],
                pending_notifications: 0,
            },
        };
        fs::create_dir_all(root()).map_err(|_| "cannot access monitors")?;
        fs::create_dir(root().join(&monitor.summary.monitor_id))
            .map_err(|_| "cannot create monitor")?;
        monitor.save()?;
        Ok(Json(monitor.summary))
    }

    #[tool(
        description = "List your monitors.",
        annotations(read_only_hint = true)
    )]
    async fn monitor_list(&self) -> Result<Json<Monitors>, String> {
        let owner = self.owner.clone();
        let monitors = tokio::task::spawn_blocking(move || {
            monitors()
                .filter(|m| m.owner == owner)
                .map(|m| m.summary)
                .collect()
        })
        .await
        .map_err(|_| "cannot list monitors")?;
        Ok(Json(Monitors { monitors }))
    }

    #[tool(
        description = "Get the latest 32 changes to your monitor.",
        annotations(read_only_hint = true)
    )]
    async fn monitor_history(
        &self,
        Parameters(a): Parameters<Id>,
    ) -> Result<Json<History>, String> {
        let state = self.owned_monitor(&a.monitor_id)?;
        Ok(Json(History {
            monitor: state.summary,
            changes: state.changes,
            note: UNTRUSTED.into(),
        }))
    }

    #[tool(
        description = "Stop scheduled and manual checks and notification retries. Retain change history."
    )]
    async fn monitor_stop(&self, Parameters(a): Parameters<Id>) -> Result<Json<Summary>, String> {
        let (mut state, _guard) = Monitor::lock(self, &a.monitor_id)?;
        state.summary.active = false;
        state.summary.status = Status::Stopped;
        state.summary.next_check = None;
        state.save()?;
        Ok(Json(state.summary))
    }

    #[tool(description = "Fetch all watched URLs now. Persist changes and send pending webhooks.")]
    async fn monitor_check(&self, Parameters(a): Parameters<Id>) -> Result<Json<Summary>, String> {
        self.check_monitor(&a.monitor_id, false).await.map(Json)
    }
}

impl Hook {
    async fn deliver(&self, event: &Event) -> bool {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5));
        let target = match self {
            Self::Off => return false,
            Self::Public(url) if public(url) => {
                builder = builder.dns_resolver(Arc::new(crate::fetch::public_resolver()));
                url.clone()
            }
            Self::Configured => match configured_hook() {
                Some(url) => url,
                None => return false,
            },
            _ => return false,
        };
        let Ok(client) = builder.build() else {
            return false;
        };
        client
            .post(target)
            .header("Idempotency-Key", &event.event_id)
            .json(event)
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }
}

enum Observation {
    Current(Option<Snapshot>),
    Withdrawn,
    Paused,
}

async fn observe(reader: &crate::fetch::PageReader, url: &str) -> Result<Observation, String> {
    let (page, _, _) =
        crate::web::crawl_api::job_page(reader, url, 0, Default::default(), &[]).await?;
    let rules = page.directives();
    if rules.noindex {
        return Ok(Observation::Withdrawn);
    }
    if matches!(
        page.error_kind,
        Some(
            "robots"
                | "challenge"
                | "access_denied"
                | "login_required"
                | "indeterminate"
                | "rate_limited"
        )
    ) {
        return Ok(Observation::Paused);
    }
    if let Some(error) = page.error {
        if error.starts_with("the page answered 404") || error.starts_with("the page answered 410")
        {
            return Ok(Observation::Current(None));
        }
        return Err(error);
    }
    Ok(Observation::Current(Some(Snapshot {
        digest: page.digest.ok_or("missing digest")?,
        excerpt: page
            .markdown
            .unwrap_or_default()
            .chars()
            .take(rules.max_snippet.unwrap_or(4000).min(4000))
            .collect(),
    })))
}

impl Monitor {
    async fn flush(&mut self) -> Result<(), String> {
        for event in &mut self.changes {
            if !event.pending {
                continue;
            }
            if !self.hook.deliver(event).await {
                break;
            }
            event.pending = false;
            self.summary.pending_notifications -= 1;
        }
        self.save()
    }

    fn record(&mut self, url: String, after: Option<Snapshot>, at: i64) -> Result<Status, String> {
        let Some(before) = self.pages.insert(url.clone(), after.clone()) else {
            return Ok(Status::Baseline);
        };
        let kind = match (&before, &after) {
            (None, Some(_)) => Kind::Added,
            (Some(_), None) => Kind::Removed,
            (Some(a), Some(b)) if a.digest != b.digest => Kind::Changed,
            _ => return Ok(Status::Unchanged),
        };
        // Show the first differing passage, including enough common context to locate it.
        let offset = match (&before, &after) {
            (Some(a), Some(b)) if a.excerpt != b.excerpt => a
                .excerpt
                .chars()
                .zip(b.excerpt.chars())
                .take_while(|(a, b)| a == b)
                .count()
                .saturating_sub(80),
            _ => 0,
        };
        let passage = |s: Snapshot| Snapshot {
            digest: s.digest,
            excerpt: s.excerpt.chars().skip(offset).take(400).collect(),
        };
        let pending = !matches!(self.hook, Hook::Off);
        if self.changes.len() == 32 {
            self.changes.pop_front();
        }
        self.summary.pending_notifications += usize::from(pending);
        self.changes.push_back(Event {
            event_id: random_id()?,
            monitor_id: self.summary.monitor_id.clone(),
            checked_at: at,
            url,
            kind,
            before: before.map(passage),
            after: after.map(passage),
            pending,
        });
        Ok(Status::Changed)
    }

    fn due(&self) -> bool {
        self.summary.active && self.summary.next_check.is_some_and(|n| n <= now())
    }
}

static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

impl McpServer {
    async fn check_monitor(&self, id: &str, scheduled: bool) -> Result<Summary, String> {
        self.monitor_access()?;
        let _slot = SLOTS.try_acquire().map_err(|_| "monitor workers busy")?;
        let (mut state, _guard) = Monitor::lock(self, id)?;
        if !state.summary.active {
            return Err("monitor stopped".into());
        }
        if scheduled && !state.due() {
            return Ok(state.summary);
        }
        let at = now();
        let interval = state.summary.interval_seconds;
        state.summary.next_check = (interval > 0).then_some(at + interval as i64);
        if state.summary.pending_notifications > 0 {
            state.flush().await?;
            // Keep enough room for all observations without evicting an unsent event.
            if state.summary.pending_notifications + state.summary.urls.len() > 32 {
                return Err("webhook backlog full; retry when the receiver is available".into());
            }
        }
        let delivery_failed = state.summary.pending_notifications > 0;
        let reader = self.pages.isolated_cache().explicit_read(None);
        let mut status = Status::Unchanged;
        state.summary.failed_urls.clear();
        for url in state.summary.urls.clone() {
            if scheduled && state.summary.paused_urls.contains(&url) {
                continue;
            }
            let observation = observe(&reader, &url).await;
            if observation.is_ok() {
                state
                    .summary
                    .paused_urls
                    .retain(|candidate| candidate != &url);
            }
            match observation {
                Ok(Observation::Paused) => {
                    state.summary.paused_urls.push(url.clone());
                    state.summary.failed_urls.push(url);
                }
                Ok(Observation::Withdrawn) => {
                    // Drop the schedule, any saved excerpt and pending events.
                    // A later explicitly authorized monitor can start afresh.
                    state.pages.remove(&url);
                    state.changes.retain(|event| event.url != url);
                    state.summary.pending_notifications =
                        state.changes.iter().filter(|event| event.pending).count();
                    state.summary.urls.retain(|candidate| candidate != &url);
                    state.summary.failed_urls.push(url);
                    if state.summary.urls.is_empty() {
                        state.summary.next_check = None;
                        state.summary.active = false;
                    }
                }
                Ok(Observation::Current(snapshot)) => match state.record(url, snapshot, at)? {
                    Status::Changed => status = Status::Changed,
                    Status::Baseline if status == Status::Unchanged => status = Status::Baseline,
                    _ => {}
                },
                Err(_) => state.summary.failed_urls.push(url),
            }
        }
        if state.summary.paused_urls.len() == state.summary.urls.len() {
            state.summary.next_check = None;
        }
        if !state.summary.failed_urls.is_empty() || !state.summary.paused_urls.is_empty() {
            status = Status::Incomplete;
        }
        state.summary.status = status;
        state.summary.last_checked = Some(at);
        // Checkpoints include the outbox before any POST. Receivers deduplicate event_id.
        state.save()?;
        if state.summary.pending_notifications > 0 && !delivery_failed {
            state.flush().await?;
        }
        Ok(state.summary)
    }
}

pub fn schedule(state: &AppState) {
    if !agent::direct_fetch() {
        return;
    }
    let mut servers = BTreeMap::new();
    if !state.settings().mcp.auth_token.is_empty()
        && let Ok(server) = McpServer::new(state.searcher.clone())
    {
        servers.insert(String::new(), server);
    }
    for access in &state.settings().mcp.agents {
        if let Ok(server) = McpServer::restricted(Arc::new(state.searcher.for_agent()), access) {
            servers.insert(access.name.clone(), server);
        }
    }
    servers.retain(|_, s| {
        s.direct
            && s.tool_router.has_route("monitor_check")
            && s.tool_router.has_route("monitor_create")
    });
    if servers.is_empty() {
        return;
    }
    tokio::spawn(async move {
        loop {
            let due = tokio::task::spawn_blocking(|| {
                monitors()
                    .filter(Monitor::due)
                    .map(|m| (m.owner, m.summary.monitor_id))
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for (owner, id) in due {
                if let Some(server) = servers.get(&owner)
                    && let Err(error) = server.check_monitor(&id, true).await
                {
                    tracing::warn!(%error,"scheduled monitor check failed");
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        http::StatusCode,
        routing::{get, post},
    };
    use rmcp::model::CallToolRequestParams;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn monitor_reports_changes_and_retries_only_pending_events() {
        // Keep the worker's job directory and trusted hook private to this test.
        if let Ok(address) = std::env::var("XYZ_TEST_MONITOR_FIXTURE") {
            let addr = address.parse::<std::net::SocketAddr>().unwrap();
            let searcher = Searcher::new(crate::settings::Settings::defaults()).unwrap();
            let server = McpServer::with_page_overrides(
                Arc::new(searcher),
                &[("monitor.test".into(), addr)],
            )
            .unwrap();
            let (tx, rx) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let _ = server.serve(tx).await.unwrap().waiting().await;
            });
            let client = ().serve(rx).await.unwrap();
            let call = async |name: &'static str, args: Value| {
                let result = client
                    .call_tool(
                        CallToolRequestParams::new(name)
                            .with_arguments(args.as_object().unwrap().clone()),
                    )
                    .await
                    .unwrap();
                assert_ne!(result.is_error, Some(true), "{result:?}");
                result.structured_content.unwrap()
            };
            let created = call(
                "monitor_create",
                json!({"urls":[format!("http://monitor.test:{}/",addr.port())],"notify":true}),
            )
            .await;
            let query = json!({"monitor_id":created["monitor_id"]});
            for (expected, pending) in [
                ("baseline", 0),
                ("unchanged", 0),
                ("changed", 1),
                ("unchanged", 0),
                ("incomplete", 0),
                ("incomplete", 0),
                ("unchanged", 0),
                ("changed", 0),
                ("changed", 0),
            ] {
                let checked = call("monitor_check", query.clone()).await;
                assert_eq!(checked["status"], expected, "{checked}");
                assert_eq!(checked["pending_notifications"], pending);
            }
            let history = call("monitor_history", query).await;
            let changes = history["changes"].as_array().unwrap();
            assert_eq!(changes.len(), 3);
            assert_eq!(changes[0]["kind"], "changed");
            assert!(
                changes[0]["before"]["excerpt"]
                    .as_str()
                    .unwrap()
                    .contains("First")
            );
            assert!(
                changes[0]["after"]["excerpt"]
                    .as_str()
                    .unwrap()
                    .contains("Second")
            );
            assert_ne!(
                changes[0]["before"]["digest"],
                changes[0]["after"]["digest"]
            );
            assert_eq!(changes[1]["kind"], "removed");
            assert_eq!(changes[2]["kind"], "added");
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let deliveries = Arc::new(Mutex::new(Vec::<String>::new()));
        let capture = deliveries.clone();
        let round = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /\n" }))
            .route(
                "/",
                get(move || {
                    let n = round.fetch_add(1, Ordering::SeqCst);
                    async move {
                        let (code, text) = match n {
                            0 | 1 => (StatusCode::OK, "First"),
                            4 => (StatusCode::FORBIDDEN, "Blocked"),
                            5 => {
                                return (
                                    StatusCode::OK,
                                    axum::response::Html(
                                        "<main>Verify you are human to continue.</main>".to_owned(),
                                    ),
                                );
                            }
                            7 => (StatusCode::GONE, "Gone"),
                            _ => (StatusCode::OK, "Second"),
                        };
                        (
                            code,
                            axum::response::Html(format!(
                                "<main><p>{} {text}</p></main>",
                                "common ".repeat(100)
                            )),
                        )
                    }
                }),
            )
            .route(
                "/hook",
                post(
                    move |headers: axum::http::HeaderMap, axum::Json(data): axum::Json<Value>| {
                        let target = capture.clone();
                        async move {
                            let mut seen = target.lock().unwrap();
                            let id = data["event_id"].as_str().unwrap();
                            assert_eq!(headers["idempotency-key"], id);
                            seen.push(id.to_owned());
                            if seen.len() == 1 {
                                StatusCode::BAD_GATEWAY
                            } else {
                                StatusCode::NO_CONTENT
                            }
                        }
                    },
                ),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let test = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mcp::monitor::tests::monitor_reports_changes_and_retries_only_pending_events",
                "--nocapture",
            ])
            .env("XYZ_TEST_MONITOR_FIXTURE", address.to_string())
            .env("XYZ_JOB_DIR", tmp.path())
            .env("XYZ_TOOLS", "full")
            .env("XYZ_ALLOW_FETCH", "1")
            .env("XYZ_WEBHOOK_URL", format!("http://{address}/hook"))
            .output()
            .unwrap();
        assert!(
            test.status.success(),
            "{}{}",
            String::from_utf8_lossy(&test.stdout),
            String::from_utf8_lossy(&test.stderr)
        );
        let seen = deliveries.lock().unwrap();
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[0], seen[1]);
        assert_ne!(seen[1], seen[2]);
        assert_ne!(seen[2], seen[3]);
    }
}
