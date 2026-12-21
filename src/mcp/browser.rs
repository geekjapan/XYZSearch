// SPDX-License-Identifier: AGPL-3.0-or-later
//! Only the sandbox keeps browser state. REST creates a new MCP server per
//! request, so each operation supplies the authenticated owner and opaque ID.
mod accessibility;
pub(super) mod facts;

use super::*;
use crate::fetch::AccessIssue;
use scraper::Element;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Action {
    Click {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<accessibility::Target>,
    },
    Write {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<accessibility::Target>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        text: String,
    },
    Scroll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<Direction>,
    },
    /// Supply either a CSS selector or milliseconds.
    Wait {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milliseconds: Option<u32>,
    },
    Press {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<accessibility::Target>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        key: Key,
    },
    Scrape {},
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(super) enum Direction {
    Up,
    Down,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) enum Key {
    Enter,
    Tab,
    Escape,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Backspace,
    Space,
    PageUp,
    PageDown,
    Home,
    End,
}

fn valid_css(css: &str) -> bool {
    !css.trim().is_empty() && css.len() <= 512 && !css.contains(">>")
}

impl Action {
    fn target(&self) -> Option<&accessibility::Target> {
        match self {
            Self::Click { target, .. }
            | Self::Write { target, .. }
            | Self::Press { target, .. } => target.as_ref(),
            _ => None,
        }
    }
}

fn validate(actions: &[Action]) -> Result<(), String> {
    if actions.len() > 12 {
        return Err("at most 12 actions per call".into());
    }
    let mut delay = 0;
    for action in actions {
        let selector = match action {
            Action::Click { selector, target } if selector.is_some() || target.is_some() => {
                selector.as_ref()
            }
            Action::Write { selector, text, .. } if text.len() <= 4096 => selector.as_ref(),
            Action::Press { selector, .. } => selector.as_ref(),
            Action::Wait {
                selector: Some(selector),
                milliseconds: None,
            } => Some(selector),
            Action::Wait {
                selector: None,
                milliseconds: Some(ms),
            } if *ms <= 5000 => {
                delay += ms;
                if delay > 10_000 {
                    return Err("total wait exceeds 10000ms".into());
                }
                None
            }
            Action::Scroll { .. } | Action::Scrape {} => None,
            _ => return Err("invalid action parameters".into()),
        };
        if action
            .target()
            .is_some_and(|target| selector.is_some() || !target.valid())
        {
            return Err("supply either a CSS selector or a valid accessibility target".into());
        }
        if selector.is_some_and(|css| !valid_css(css)) {
            return Err("supply a CSS selector up to 512 bytes".into());
        }
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    pub(super) accessibility: Option<accessibility::Options>,
    pub(super) url: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Interact {
    pub(super) accessibility: Option<accessibility::Options>,
    pub(super) session_id: String,
    /// Up to 12 ordered operations. An empty array reads the current page.
    #[schemars(length(max = 12))]
    pub(super) actions: Vec<Action>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Close {
    pub(super) session_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ActionScrape {
    #[serde(flatten)]
    args: ScrapePageArgs,
    #[serde(default)]
    #[schemars(length(max = 12))]
    actions: Vec<Action>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentUnavailable {
    status_code: u16,
    challenged: bool,
}

#[derive(Deserialize)]
struct Document {
    accessibility: Option<accessibility::View>,
    #[serde(default)]
    id: String,
    url: String,
    title: String,
    html: String,
    layout: Option<crate::content::Layout>,
    #[serde(default, rename = "xRobotsTag")]
    x_robots_tag: Vec<String>,
    http: Option<crate::fetch::HttpMetadata>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Snapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    accessibility: Option<accessibility::View>,
    #[serde(skip)]
    pub(super) facts: Vec<facts::Fact>,
    pub(super) session_id: String,
    pub(super) url: String,
    pub(super) title: String,
    pub(super) markdown: String,
    pub(super) visibility: crate::content::Visibility,
    pub(super) controls: Vec<Control>,
    pub(super) truncated: bool,
    pub(super) note: String,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Control {
    #[serde(skip)]
    pub(super) same_origin_link: bool,
    pub(super) selector: String,
    pub(super) kind: String,
    pub(super) label: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub(super) struct Closed {
    pub(super) closed: bool,
}

fn check_id(id: &str) -> Result<(), String> {
    if id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err("invalid browser session_id".into())
    }
}

// Use only element positions from the DOM, never caller-controlled CSS fragments.
fn control(
    element: scraper::ElementRef<'_>,
    base: Option<&reqwest::Url>,
    origin: &url::Origin,
    follow: bool,
) -> Option<Control> {
    if !crate::content::visibility::displayed(element)
        || (element.value().name() == "input"
            && element
                .attr("type")
                .is_some_and(|v| v.eq_ignore_ascii_case("password")))
    {
        return None;
    }
    let mut path = Vec::new();
    let mut node = element;
    while let Some(parent) = node.parent_element() {
        if path.len() >= 24 {
            return None;
        }
        let n = parent.child_elements().position(|child| child == node)? + 1;
        path.push(format!(":nth-child({n})"));
        node = parent;
    }
    path.push("html".into());
    path.reverse();
    let label = element
        .attr("aria-label")
        .or_else(|| element.attr("placeholder"))
        .or_else(|| element.attr("name"))
        .map(|s| s.chars().take(120).collect::<String>())
        .unwrap_or_else(|| {
            element
                .descendants()
                .take(1024)
                .filter_map(|node| {
                    let text = node.value().as_text()?;
                    let parent = node.parent().and_then(scraper::ElementRef::wrap)?;
                    (crate::content::visibility::displayed(parent)
                        && !matches!(
                            parent.value().name(),
                            "script" | "style" | "template" | "noscript"
                        ))
                    .then_some(text)
                })
                .flat_map(|text| text.chars())
                .take(120)
                .collect()
        });
    let label = crate::content::visibility::prose(&label).into_owned();
    let same_origin_link = follow
        && element.value().name() == "a"
        && !element
            .attr("rel")
            .is_some_and(crate::crawl::rel_forbids_following)
        && element.attr("download").is_none()
        && element.attr("onclick").is_none()
        && element
            .attr("href")
            .and_then(|href| base?.join(href).ok())
            .is_some_and(|url| {
                url.origin() == *origin && url.username().is_empty() && url.password().is_none()
            });
    Some(Control {
        same_origin_link,
        selector: path.join(">"),
        kind: element.value().name().to_owned(),
        label,
    })
}

fn discard_editable_text(document: &mut scraper::Html) {
    use ego_tree::iter::Edge;
    let selector = scraper::Selector::parse(
        "textarea,[contenteditable]:not([contenteditable=false i]),[role=textbox i],[role=searchbox i]",
    ).unwrap();
    let mut editable = None;
    let mut values = Vec::new();
    for edge in document.root_element().traverse() {
        match edge {
            Edge::Open(node)
                if editable.is_none()
                    && scraper::ElementRef::wrap(node).is_some_and(|el| selector.matches(&el)) =>
            {
                editable = Some(node.id());
            }
            Edge::Open(node) if editable.is_some() && node.value().is_text() => {
                values.push(node.id())
            }
            Edge::Close(node) if editable == Some(node.id()) => editable = None,
            _ => {}
        }
    }
    for id in values {
        document.tree.get_mut(id).unwrap().detach();
    }
}

impl Document {
    fn header_directives(&self) -> crate::crawl::Directives {
        crate::crawl::header_fields(
            self.x_robots_tag.iter().map(String::as_str),
            crate::crawl::WEB_AGENT,
        )
    }

    fn snapshot(self) -> Snapshot {
        let mut document = scraper::Html::parse_document(&self.html);
        let visibility =
            crate::content::visibility::apply_layout(&mut document, self.layout.as_ref());
        discard_editable_text(&mut document);
        let base = crate::content::document_base(&document, &self.url);
        let follow = !self.header_directives().nofollow
            && !crate::crawl::meta_directives(&document, crate::crawl::WEB_AGENT).nofollow;
        let markdown = crate::content::main_markdown(&document, base.as_ref(), usize::MAX);
        let selector = scraper::Selector::parse("a[href],button,input:not([type=hidden]):not([type=file]),textarea,select,[role=button]").unwrap();
        let origin = reqwest::Url::parse(&self.url)
            .expect("validated browser URL")
            .origin();
        let mut controls: Vec<_> = document
            .select(&selector)
            .take(41)
            .filter_map(|el| control(el, base.as_ref(), &origin, follow))
            .collect();
        let truncated = markdown.chars().count() > DEFAULT_READ_CHARS || controls.len() > 40;
        controls.truncate(40);
        Snapshot {
            accessibility: self.accessibility,
            facts: facts::extract(&document),
            visibility,
            session_id: self.id,
            url: self.url,
            title: crate::content::visibility::prose(&self.title)
                .chars()
                .take(512)
                .collect(),
            markdown: crate::content::truncate_markdown(&markdown, DEFAULT_READ_CHARS),
            controls,
            truncated,
            note: UNTRUSTED.into(),
        }
    }
}

impl McpServer {
    async fn browser_call<T: serde::de::DeserializeOwned>(
        &self,
        operation: &str,
        mut payload: Value,
    ) -> Result<T, String> {
        if !self.direct {
            return Err("browser requires direct fetch permission".into());
        }
        let base = self
            .browser_url
            .as_deref()
            .ok_or("set XYZ_BROWSER_URL to enable browser sessions")?;
        if let Some(url) = payload["url"].as_str() {
            payload["robotsPolicy"] = self.pages.browser_policy(url, false).await?;
        }
        payload["owner"] = json!(self.owner);
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(45))
            .build()
            .map_err(|_| "browser client unavailable")?;
        let mut response = client
            .post(format!(
                "{}/session/{operation}",
                base.trim_end_matches('/')
            ))
            .json(&payload)
            .send()
            .await
            .map_err(|_| "browser unavailable or timed out")?;
        let status = response.status();
        if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY && operation == "interact" {
            return Err("browser target is stale or ambiguous. Read the current accessibility snapshot before choosing another target".into());
        }
        if !status.is_success() && status != reqwest::StatusCode::BAD_GATEWAY {
            return Err(format!("browser operation failed ({status})"));
        }
        let limit = if status.is_success() { 4_100_000 } else { 1024 };
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "incomplete browser response")?
        {
            if body.len() + chunk.len() > limit {
                return Err("browser response too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            if let Ok(reply) = serde_json::from_slice::<DocumentUnavailable>(&body)
                && let Some(issue) =
                    AccessIssue::for_navigation(reply.status_code, reply.challenged)
            {
                return Err(issue.to_string());
            }
            return Err(format!("browser operation failed ({status})"));
        }
        serde_json::from_slice(&body).map_err(|_| "invalid browser response".into())
    }

    async fn browser_document(&self, operation: &str, payload: Value) -> Result<Document, String> {
        let mut document: Document = self.browser_call(operation, payload).await?;
        let checked = async {
            if document.html.len() > 2_000_000 {
                return Err("browser document exceeds 2 MB".to_string());
            }
            self.pages.check_browser_target(&document.url).await?;
            if let Some(issue) = document
                .http
                .as_ref()
                .and_then(|http| AccessIssue::for_status(http.status_code))
            {
                return Err(issue.to_string());
            }
            let url = reqwest::Url::parse(&document.url).map_err(|_| "invalid browser URL")?;
            let html = std::mem::take(&mut document.html);
            document.html = crate::fetch::check_html(&url, html).await?;
            Ok(())
        }
        .await;
        if checked.is_err() && operation != "scrape" && check_id(&document.id).is_ok() {
            let _ = self
                .browser_call::<Closed>("close", json!({"id":document.id}))
                .await;
        }
        checked?;
        Ok(document)
    }

    async fn browser_snapshot(
        &self,
        operation: &str,
        mut payload: Value,
        options: Option<accessibility::Options>,
    ) -> Result<Json<Snapshot>, String> {
        if let Some(options) = &options {
            options.check()?;
            payload["accessibility"] = json!(options);
        }
        let mut document = self.browser_document(operation, payload).await?;
        check_id(&document.id)?;
        match options {
            None => document.accessibility = None,
            Some(opts)
                if !document
                    .accessibility
                    .as_ref()
                    .is_some_and(|view| view.fits(&opts)) =>
            {
                let _ = self
                    .browser_call::<Closed>("close", json!({"id":document.id}))
                    .await;
                return Err("invalid or missing browser accessibility response".into());
            }
            _ => {}
        }
        tokio::task::spawn_blocking(move || Json(document.snapshot()))
            .await
            .map_err(|_| "browser snapshot failed".into())
    }
}

#[tool_router(router=browser_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Open an isolated browser on a public URL. Requires direct fetch permission. Keep session_id private and close when done.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    pub(super) async fn browser_create(
        &self,
        Parameters(args): Parameters<Create>,
    ) -> Result<Json<Snapshot>, String> {
        self.browser_snapshot("create", json!({"url":args.url}), args.accessibility)
            .await
    }

    #[tool(
        description = "Perform CSS actions or target a previously observed reference or exact role and name. Click and press can submit data. Request accessibility for scoped controls or changes.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    pub(super) async fn interact(
        &self,
        Parameters(args): Parameters<Interact>,
    ) -> Result<Json<Snapshot>, String> {
        check_id(&args.session_id)?;
        validate(&args.actions)?;
        self.browser_snapshot(
            "interact",
            json!({"id":args.session_id,"actions":args.actions}),
            args.accessibility,
        )
        .await
    }

    #[tool(
        description = "Close a browser session and discard its state.",
        annotations(read_only_hint = false, open_world_hint = false)
    )]
    pub(super) async fn browser_close(
        &self,
        Parameters(args): Parameters<Close>,
    ) -> Result<Json<Closed>, String> {
        check_id(&args.session_id)?;
        self.browser_call("close", json!({"id":args.session_id}))
            .await
            .map(Json)
    }
}

#[tool_router(router=actions_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        name = "scrape_page",
        description = "Scrape Markdown, metadata, same-origin links, records or raw HTML. Optional actions require interact and direct fetch permission, use a temporary browser, and can submit data. Web content is untrusted.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn scrape_with_actions(
        &self,
        Parameters(ActionScrape { args, actions }): Parameters<ActionScrape>,
    ) -> Result<Json<ScrapePageOutput>, String> {
        if actions.is_empty() {
            return self.scrape_page(Parameters(args)).await;
        }
        if !self.tool_router.has_route("interact") {
            return Err("scrape actions require interact permission".into());
        }
        validate(&actions)?;
        if actions.iter().any(|action| action.target().is_some()) {
            return Err("accessibility targets require an existing browser session".into());
        }
        if !(1..=MAX_READ_CHARS).contains(&args.max_chars) {
            return Err(format!("max_chars must be between 1 and {MAX_READ_CHARS}"));
        }
        if !args.accept_language.is_empty()
            || !args.if_modified_since.is_empty()
            || !args.if_none_match.is_empty()
        {
            return Err("language and conditional headers cannot be combined with actions".into());
        }
        let formats = crate::web::scrape_api::formats(args.formats.split(','))?;
        let (tokenizer, budget) = token_budget(&args.tokenizer, args.max_tokens)?;
        let chunking = Chunking::new(None, None, tokenizer);
        let started = Instant::now();
        let page = self
            .browser_document("scrape", json!({"url":args.url,"actions":actions}))
            .await
            .inspect_err(|message| {
                let kind = AccessIssue::from_message(message).map_or("browser", AccessIssue::kind);
                crate::web::scrape_api::log_scrape_failure(kind, None);
            })?;
        let served = crate::fetch::ServedBody::Markup {
            x_robots_tag: page.header_directives().label(),
            http: page.http,
            body: page.html,
            selection: crate::content::Selection::browser(page.layout),
            last_modified: None,
            etag: None,
            link_header: None,
        };
        let (mut result, _) = crate::web::scrape_api::scrape_markup(
            served,
            page.url,
            &ScrapeOptions {
                formats,
                max_chars: args.max_chars,
                include_fingerprint: args.include_fingerprint,
                chunking,
            },
        )
        .await
        .map_err(|_| "browser document could not be processed")?;
        result.elapsed_ms = started.elapsed().as_millis() as u64;
        Self::scrape_output(result, budget, chunking).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::{Path, State},
        routing::{get, post},
    };
    use rmcp::model::CallToolRequestParams;

    #[test]
    fn browser_tools_require_an_interactive_profile() {
        for profile in ["full", "crawler", "essential", "research", "search"] {
            let tools = McpServer::profile_router(profile).unwrap();
            let enabled = matches!(profile, "full" | "crawler");
            for name in ["browser_create", "interact", "browser_close"] {
                assert_eq!(tools.has_route(name), enabled, "{profile}: {name}");
            }
            if enabled {
                let scrape = tools.get("scrape_page").unwrap();
                assert!(scrape.input_schema["properties"].get("actions").is_some());
                assert_eq!(
                    scrape.annotations.as_ref().unwrap().read_only_hint,
                    Some(false)
                );
            }
        }
    }

    const ID: &str = "1234567890abcdef1234567890abcdef";

    async fn worker(
        State(url): State<String>,
        Path(op): Path<String>,
        axum::Json(body): axum::Json<Value>,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        assert_eq!(body["owner"], "alice");
        if matches!(op.as_str(), "close" | "interact") {
            assert_eq!(body["id"], ID);
        } else {
            assert_eq!(body["url"], url);
            assert_eq!(
                body["robotsPolicy"]["rules"],
                json!([{"allow":false, "pattern":"/blocked"}])
            );
        }
        if let Some(options) = body.get("accessibility") {
            assert_eq!(options["scope"], "#panel");
            let tree = if op == "create" {
                json!({"mode":"full", "items":[{"role":"button","name":"設定","state":{"expanded":false},"ref":"0123456789abcdef01234567"}],"truncated":false})
            } else {
                assert_eq!(options["diff"], true);
                assert_eq!(
                    body["actions"],
                    json!([
                        {"type":"click","target":{"role":"button","name":"設定"}},
                        {"type":"press","target":{"ref":"0123456789abcdef01234567"},"key":"Enter"}
                    ])
                );
                json!({"mode":"diff","added":[],"changed":[],"removed":["0123456789abcdef01234567"],"truncated":false})
            };
            return axum::Json(json!({
                "id":ID, "url":url, "title":"Settings", "accessibility":tree,
                "html":"<main id=panel><button>設定</button><aside><input type=password aria-label='secret-field'></aside><textarea>secret-entry</textarea></main>"
            })).into_response();
        }
        if body["actions"][0]["milliseconds"] == 75 {
            return axum::Json(json!({
                "url":url, "title":"Waited", "html":"<main>人間であることを確認してください。</main>", "id":ID
            })).into_response();
        }
        if body["actions"][0]["milliseconds"] == 80 {
            return axum::Json(json!({
                "url":url, "title":"Waited", "html":"<main>Private</main>", "id":ID,
                "http":{"status_code":403}
            }))
            .into_response();
        }
        if body["actions"][0]["milliseconds"] == 85 {
            return (
                axum::http::StatusCode::BAD_GATEWAY,
                axum::Json(json!({
                    "error":"Document unavailable","statusCode":429,"challenged":false
                })),
            )
                .into_response();
        }
        let text = match op.as_str() {
            "create" => "Ready",
            "close" => return axum::Json(json!({"closed":true})).into_response(),
            "scrape" if body["actions"] == json!([{"type":"wait","milliseconds":50}]) => {
                return axum::Json(json!({
                    "url":url,"title":"Waited","html":"<main>Ready</main>",
                    "xRobotsTag":["another-bot: noindex", "nosnippet"],
                    "http":{"status_code":203,"content_type":"text/html; charset=utf-8"}
                }))
                .into_response();
            }
            "interact" | "scrape" => {
                assert_eq!(
                    body["actions"],
                    json!([{"type":"click","selector":"button"}])
                );
                "Saved"
            }
            _ => panic!("unexpected worker operation"),
        };
        axum::Json(json!({
            "id":ID, "url":url, "title":"Sample",
            "html":format!("<title>Sample</title><main><button>Save</button><p>{text}</p><a href='/again'>Again</a><p>maskedexample</p></main>"),
            "layout":"+html:2,+body:1,+main:4,+button:0,+p:0,+a:0,-p:0"
        })).into_response()
    }

    #[test]
    fn visibility_separates_controls_and_accessible_labels_from_evidence() {
        let document: Document = serde_json::from_value(json!({
            "url":"https://example.org/", "title":"Article",
            "html": format!("{}<button style='opacity:0'>maskedexample</button><button>Visible<span hidden>maskedexample</span></button>",
                include_str!("../../tests/fixtures/extraction/visibility.html")),
        })).unwrap();
        let page = document.snapshot();
        assert_eq!(page.controls.len(), 2);
        assert_eq!(page.controls[0].label, "Accessible label");
        assert_eq!(page.controls[1].label, "Visible");
        assert!(!page.markdown.contains("Accessible label"));
        assert!(!page.markdown.contains("maskedexample"));
        assert!(
            page.facts
                .iter()
                .all(|fact| !fact.text.contains("maskedexample"))
        );
        assert!(
            page.facts
                .iter()
                .any(|fact| fact.text.contains("Rust ownership gives"))
        );
    }

    #[test]
    fn visibility_applies_layout_to_browser_facts_and_controls_at_the_original_positions() {
        let document: Document = serde_json::from_value(json!({
            "url":"https://example.org/", "title":"Article",
            "html":"<main><p>maskedexample</p><button>maskedexample</button><button>Next</button><p>Here</p></main>",
            "layout":"+html:2,+body:1,+main:4,-p:0,-button:0,+button:0,+p:0",
        })).unwrap();
        let page = document.snapshot();
        assert_eq!(page.controls.len(), 1);
        assert_eq!(page.controls[0].label, "Next");
        assert!(page.controls[0].selector.ends_with(":nth-child(3)"));
        assert!(!page.markdown.contains("maskedexample"));
        assert_eq!(page.facts.len(), 1);
        assert_eq!(page.facts[0].text, "Here");
    }

    #[test]
    fn visibility_discards_all_observations_if_the_snapshot_tree_changed() {
        for rows in [
            "+html:2,+body:1,+main:2,-p:0",
            "+html:2,+body:1,+main:2,-p:0,+div:0",
            "+html:2,+body:1,+main:2,-p:0,+p:1",
            "+html:2,+body:1,+main:2,-p:0,+p:0,+p:0",
        ] {
            let document: Document = serde_json::from_value(json!({
                "url":"https://example.org/", "title":"Article",
                "html":"<main><p>Keep this paragraph</p><p style='display:none'>maskedexample</p></main>",
                "layout":rows,
            })).unwrap();
            let page = document.snapshot();
            assert!(matches!(
                page.visibility,
                crate::content::Visibility::HtmlOnly
            ));
            assert!(page.markdown.contains("Keep this paragraph"));
            assert!(!page.markdown.contains("maskedexample"));
        }
    }

    #[test]
    fn automatic_browser_candidates_respect_page_and_link_nofollow() {
        for (meta, tags, expected) in [
            ("", json!([]), true),
            ("<meta name=robots content=none>", json!([]), false),
            ("", json!(["nofollow"]), false),
        ] {
            let document: Document = serde_json::from_value(json!({
                "url":"https://example.org/", "title":"Article", "xRobotsTag": tags,
                "html": format!("{meta}<a href='/article'>Article</a><a href='/skip' rel='nofollow'>Skip</a>"),
            })).unwrap();
            let page = document.snapshot();
            assert_eq!(page.controls[0].same_origin_link, expected);
            assert!(!page.controls[1].same_origin_link);
        }
    }

    #[tokio::test]
    async fn mcp_checks_navigation_and_scrapes_the_rendered_document() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://example.com:{}/", addr.port());
        let worker = Router::new()
            .route(
                "/",
                get(|| async { axum::response::Html("<main>Ready</main>") }),
            )
            .route(
                "/missing",
                get(|| async {
                    (
                        axum::http::StatusCode::NOT_FOUND,
                        [("retry-after", "robots.txt asks header-canary")],
                    )
                }),
            )
            .route(
                "/unsolicited",
                get(|| async { axum::http::StatusCode::NOT_MODIFIED }),
            )
            .route(
                "/robots.txt",
                get(|| async { "User-agent: *\nDisallow: /blocked" }),
            )
            .route("/session/{op}", post(worker))
            .with_state(url.clone());
        tokio::spawn(async move { axum::serve(listener, worker).await.unwrap() });
        let searcher = Searcher::new(crate::settings::Settings::defaults()).unwrap();
        let mut server =
            McpServer::with_page_overrides(Arc::new(searcher), &[("example.com".into(), addr)])
                .unwrap();
        server.tool_router = McpServer::profile_router("full").unwrap();
        server.browser_url = Some(format!("http://{addr}"));
        server.owner = "alice".into();
        server.direct = true;
        let (tx, rx) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = server.serve(tx).await.unwrap().waiting().await;
        });
        let client = ().serve(rx).await.unwrap();
        let call = async |name: &'static str, args: Value| {
            client
                .call_tool(
                    CallToolRequestParams::new(name)
                        .with_arguments(args.as_object().unwrap().clone()),
                )
                .await
                .unwrap()
        };
        for (blocked, reason) in [
            (format!("{url}blocked"), "robots.txt"),
            ("http://127.0.0.1/".to_string(), "public HTTP"),
        ] {
            let response = call("browser_create", json!({"url":blocked})).await;
            assert_eq!(response.is_error, Some(true), "{response:?}");
            assert!(format!("{:?}", response.content).contains(reason));
        }
        let created = call("browser_create", json!({"url":url}))
            .await
            .structured_content
            .unwrap();
        assert_eq!(created["session_id"], ID);
        assert!(created.get("facts").is_none());
        assert_eq!(created["controls"][0]["label"], "Save");
        assert!(created.get("accessibility").is_none());
        let scoped = call(
            "browser_create",
            json!({"url":url,"accessibility":{"scope":"#panel"}}),
        )
        .await
        .structured_content
        .unwrap();
        assert_eq!(scoped["accessibility"]["items"][0]["name"], "設定");
        assert!(!scoped.to_string().contains("secret-"));
        let diff = call(
            "interact",
            json!({
                "session_id":ID, "accessibility":{"scope":"#panel","diff":true},
                "actions":[{"type":"click","target":{"role":"button","name":"設定"}},
                    {"type":"press","target":{"ref":"0123456789abcdef01234567"},"key":"Enter"}]
            }),
        )
        .await
        .structured_content
        .unwrap();
        assert_eq!(
            diff["accessibility"]["removed"][0],
            "0123456789abcdef01234567"
        );
        assert!(diff["accessibility"].get("items").is_none());
        assert_eq!(diff["controls"][0]["label"], "設定");
        for invalid in [
            json!({"actions":[],"accessibility":{"max_items":81}}),
            json!({"actions":[],"accessibility":{"scope":"x >> input"}}),
            json!({"actions":[{"type":"click","selector":"button","target":{"ref":"0123456789abcdef01234567"}}]}),
            json!({"actions":[{"type":"write","target":{"ref":"unknown"},"text":"secret-entry"}]}),
            json!({"actions":[{"type":"press","key":"Enter","target":{"role":"button","name":""}}]}),
        ] {
            let mut args = invalid;
            args["session_id"] = json!(ID);
            let result = call("interact", args).await;
            assert_eq!(result.is_error, Some(true));
            assert!(!format!("{:?}", result.content).contains("secret-entry"));
        }
        let css = created["controls"][0]["selector"].as_str().unwrap();
        let selector = scraper::Selector::parse(css).unwrap();
        let document = scraper::Html::parse_document("<main><button>Save</button></main>");
        assert_eq!(
            document.select(&selector).next().unwrap().value().name(),
            "button"
        );
        let actions = json!([{"type":"click","selector":"button"}]);
        for (milliseconds, kind) in [
            (75, "challenge"),
            (80, "access_denied"),
            (85, "rate_limited"),
        ] {
            let wait = json!([{"type":"wait","milliseconds":milliseconds}]);
            for (name, args) in [
                (
                    "scrape_page",
                    json!({"url":url,"formats":"raw","actions":wait}),
                ),
                ("interact", json!({"session_id":ID,"actions":wait})),
            ] {
                let reply = call(name, args).await;
                assert_eq!(reply.is_error, Some(true), "{reply:?}");
                let message = &reply.content[0].as_text().unwrap().text;
                assert!(message.ends_with(&format!("[{kind}]")), "{message}");
                assert!(!message.contains("人間") && !message.contains("Private"));
            }
        }
        let log = tempfile::NamedTempFile::new().unwrap();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_env_filter("rustxng::scrape=info")
                .with_writer(log.reopen().unwrap())
                .without_time()
                .with_ansi(false)
                .with_level(false)
                .finish(),
        );
        let page = call("interact", json!({"session_id":ID,"actions":actions}))
            .await
            .structured_content
            .unwrap();
        assert!(page["markdown"].as_str().unwrap().contains("Saved"));
        assert_eq!(page["visibility"], "computed_styles");
        assert!(!page.to_string().contains("maskedexample"));
        let reply = call(
            "scrape_page",
            json!({"url":url,"formats":"markdown,links","actions":actions}),
        )
        .await;
        assert_ne!(reply.is_error, Some(true), "{reply:?}");
        let scraped = reply.structured_content.unwrap();
        assert_eq!(scraped["links"][0], format!("{url}again"));
        assert!(scraped["markdown"].as_str().unwrap().contains("Saved"));
        assert_eq!(scraped["visibility"], "computed_styles");
        assert!(!scraped.to_string().contains("maskedexample"));
        assert!(scraped["http"].is_null());
        let waited = call(
            "scrape_page",
            json!({"url":url,"formats":"raw","actions":[{"type":"wait","milliseconds":50}]}),
        )
        .await
        .structured_content
        .unwrap();
        assert_eq!(waited["robots"], "nosnippet");
        assert_eq!(waited["http"]["status_code"], 203);
        assert_eq!(waited["http"]["content_type"], "text/html; charset=utf-8");

        let direct = call("scrape_page", json!({"url":url})).await;
        assert_eq!(direct.structured_content.unwrap()["markdown"], "Ready");
        for (args, error) in [
            (
                json!({"url":format!("{url}missing?secret=query-canary")}),
                "the page answered 404 Not Found; the site asks to retry after robots.txt asks header-canary [upstream]",
            ),
            (
                json!({"url":"http://127.0.0.1/"}),
                "only public http(s) pages can be read [ssrf]",
            ),
            (
                json!({"url":format!("{url}unsolicited")}),
                "the page answered not-modified without being asked for it [upstream]",
            ),
            (
                json!({"url":format!("{url}blocked"),"actions":actions}),
                "browser target disallowed by robots.txt",
            ),
        ] {
            let reply = call("scrape_page", args).await;
            assert_eq!(reply.is_error, Some(true));
            assert_eq!(reply.content[0].as_text().unwrap().text, error);
        }
        assert_eq!(
            std::fs::read_to_string(log.path()).unwrap(),
            "rustxng::scrape: scrape failed category=\"upstream\" upstream_status=404\n\
             rustxng::scrape: scrape failed category=\"ssrf\"\n\
             rustxng::scrape: scrape failed category=\"upstream\"\n\
             rustxng::scrape: scrape failed category=\"browser\"\n"
        );
        assert_eq!(
            call("browser_close", json!({"session_id":ID}))
                .await
                .structured_content
                .unwrap()["closed"],
            true
        );
    }
}
