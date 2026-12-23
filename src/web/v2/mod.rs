// SPDX-License-Identifier: AGPL-3.0-or-later
//! Firecrawl v2 wire formats over the authenticated XYZSearch tool session.
mod jobs;
mod pages;
mod recent;

use super::{AppState, tools};
use crate::mcp::jobs::completion::{Completion, Destination};
use crate::query::TimeRange;
use crate::settings::SearchMode;
use axum::{
    Json, Router,
    extract::{FromRequest, FromRequestParts, Request, rejection::JsonRejection},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::num::NonZeroU32;

pub(super) fn legacy_routes() -> Router<AppState> {
    Router::new().route("/scrape", post(pages::scrape))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/search", post(search))
        .route("/extract", post(extract))
        .route("/agent", post(agent))
        .route("/scrape", post(pages::scrape))
        .route("/map", post(pages::map))
        .route("/crawl", post(jobs::crawl))
        .route("/batch/scrape", post(jobs::batch))
        .route("/crawl/{id}", get(jobs::status).delete(jobs::cancel))
        .route("/batch/scrape/{id}", get(jobs::status).delete(jobs::cancel))
        .route("/browser", post(pages::create))
        .route("/interact", post(pages::create))
        .route("/browser/{id}/execute", post(pages::execute))
        .route("/interact/{id}/execute", post(pages::execute))
        .route("/browser/{id}", delete(pages::close))
        .route("/interact/{id}", delete(pages::close))
        .route(
            "/scrape/{id}/interact",
            post(pages::execute).delete(pages::close),
        )
}

fn request_id() -> Result<String, Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| {
        Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Request ID unavailable".into(),
        )
    })?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

struct Error(StatusCode, String);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut body = json!({"success":false,"error":self.1});
        if let Some(issue) = crate::fetch::AccessIssue::from_message(&self.1) {
            body["errorKind"] = issue.kind().into();
            if let Some(seconds) = crate::crawl::retry_after_secs(&self.1) {
                body["retryAfterSeconds"] = seconds.into();
            }
        }
        (self.0, Json(body)).into_response()
    }
}

impl From<JsonRejection> for Error {
    fn from(err: JsonRejection) -> Self {
        Self(err.status(), err.body_text())
    }
}

impl From<tools::Error> for Error {
    fn from((status, error): tools::Error) -> Self {
        let message = error
            .as_str()
            .or_else(|| error[0]["text"].as_str())
            .unwrap_or("Tool failed");
        if message == "job expired" {
            return Self(StatusCode::GONE, message.to_owned());
        }
        Self(status, message.to_owned())
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error(StatusCode::UNPROCESSABLE_ENTITY, message.into())
}

type Answer = Result<Json<Value>, Error>;

async fn with_timeout(
    started: tokio::time::Instant,
    timeout: Option<NonZeroU32>,
    message: &'static str,
    operation: impl Future<Output = Answer>,
) -> Answer {
    let Some(ms) = timeout else {
        return operation.await;
    };
    let deadline = started + std::time::Duration::from_millis(ms.get().into());
    let expired = || Error(StatusCode::GATEWAY_TIMEOUT, message.into());
    if deadline <= tokio::time::Instant::now() {
        return Err(expired());
    }
    tokio::time::timeout_at(deadline, operation)
        .await
        .map_err(|_| expired())?
}

struct Session {
    started: tokio::time::Instant,
    client: tools::Client,
    base: String,
    admin: bool,
}

impl FromRequestParts<AppState> for Session {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Error> {
        if parts.headers.contains_key("x-xyzsearch-firecrawl") {
            return Err(Error(
                StatusCode::LOOP_DETECTED,
                "Firecrawl integration points back to XYZSearch".into(),
            ));
        }
        Ok(Self {
            started: tokio::time::Instant::now(),
            client: tools::connect(state, &parts.headers).await?,
            admin: tools::admin(state, &parts.headers),
            base: state.base_url().trim_end_matches('/').to_owned(),
        })
    }
}

impl Session {
    async fn call(&self, name: &str, args: Value) -> Result<Value, Error> {
        let Value::Object(args) = args else {
            return Err(invalid("Expected a JSON object"));
        };
        Ok(tools::call(&self.client, name.into(), args).await?)
    }
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Webhook {
    Url(String),
    Events {
        url: String,
        events: Option<Vec<String>>,
    },
}

impl Session {
    fn receiver(&self, hook: Option<Webhook>) -> Result<Option<Destination>, Error> {
        let Some(hook) = hook else { return Ok(None) };
        if !self.admin {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Job notifications require the operator".into(),
            ));
        }
        let url = match hook {
            Webhook::Url(url) | Webhook::Events { url, events: None } => url,
            Webhook::Events {
                url,
                events: Some(events),
            } if events == ["completed"] => url,
            _ => return Err(invalid("Only a completed event is supported")),
        };
        let configured = Destination::configured().map_err(invalid)?;
        if !configured.matches(&url) {
            return Err(invalid("Unknown completion receiver"));
        }
        Ok(Some(configured))
    }
}

async fn completed(
    reply: &mut Value,
    destination: Option<Destination>,
    kind: Completion,
) -> Result<(), Error> {
    if let Some(destination) = destination {
        let id = request_id()?;
        reply["notificationDelivered"] = json!(destination.send(kind, &id).await);
        // Only asynchronous jobs have an "id" that can be polled.
        reply["eventId"] = json!(id);
    }
    Ok(())
}

struct Input<T> {
    data: T,
    python_sdk: bool,
}

impl<T: DeserializeOwned> FromRequest<AppState> for Input<T> {
    type Rejection = Error;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Error> {
        let Json(mut body) = Json::<Value>::from_request(req, state).await?;
        // Only the response shape depends on the SDK hint. Authentication
        // and authorization never use these caller-supplied tracking fields.
        let python_sdk = body
            .get("origin")
            .and_then(Value::as_str)
            .and_then(|value| value.split_once('@'))
            .is_some_and(|(client, _)| client == "python-sdk" || client.starts_with("python-sdk."));
        if let Some(fields) = body.as_object_mut() {
            fields.remove("origin");
            fields.remove("integration");
        }
        serde_json::from_value(body)
            .map(|data| Self { data, python_sdk })
            .map_err(|e| invalid(e.to_string()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Search {
    query: String,
    limit: Option<usize>,
    #[serde(default, deserialize_with = "search_timeout")]
    timeout: Option<NonZeroU32>,
    #[serde(default, deserialize_with = "recent::period")]
    tbs: Option<TimeRange>,
    mode: Option<String>,
    lang: Option<String>,
    country: Option<String>,
    #[serde(default, rename = "ignoreInvalidURLs")]
    _ignore_invalid_urls: pages::SdkDefault<false>,
    #[serde(default, rename = "asyncScraping")]
    _async_scraping: pages::SdkDefault<false>,
    #[serde(default, rename = "highlights")]
    _highlights: pages::SdkDefault<false>,
    #[serde(default)]
    domain_tools: bool,
    #[serde(default, rename = "enrichment")]
    _enrichment: pages::SdkDefault<false>,
    #[serde(default, rename = "toolDetail", deserialize_with = "compact_detail")]
    _tool_detail: (),
    #[serde(default, deserialize_with = "search_scrape")]
    scrape_options: SearchScrape,
    include_domains: Option<Vec<String>>,
    exclude_domains: Option<Vec<String>>,
    #[serde(default, deserialize_with = "search_names")]
    sources: Option<Vec<String>>,
    #[serde(default)]
    origin: Tracking,
    #[serde(default)]
    integration: Tracking,
}

impl Search {
    fn wants_exchange(&self) -> bool {
        self.sources
            .as_ref()
            .is_some_and(|names| names.iter().any(|name| name == "alexandria"))
    }
}

// Ordinary searches ignore tracking values, even those Value cannot hold.
// Only the Exchange refusal needs to know if a supplied value is a string.
#[derive(Default)]
struct Tracking {
    malformed: bool,
}

impl<'de> Deserialize<'de> for Tracking {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let raw = Box::<serde_json::value::RawValue>::deserialize(input)?;
        Ok(Self {
            malformed: !raw.get().starts_with('"'),
        })
    }
}

// domainTools depends on sources, which may follow it in the body. Check it
// here so that a refusal is still reported as a deserialization error.
struct SearchBody(Search);

impl<'de> Deserialize<'de> for SearchBody {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let search = Search::deserialize(input)?;
        if search.domain_tools && !search.wants_exchange() {
            return Err(serde::de::Error::custom(
                "domainTools: Unsupported non-default option",
            ));
        }
        Ok(Self(search))
    }
}

fn compact_detail<'de, D: serde::Deserializer<'de>>(input: D) -> Result<(), D::Error> {
    if String::deserialize(input)? == "compact" {
        Ok(())
    } else {
        Err(serde::de::Error::custom(
            "Only compact toolDetail is supported",
        ))
    }
}

fn search_names<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Vec<String>>, D::Error> {
    #[derive(Deserialize)]
    enum Named {
        #[serde(rename = "type")]
        Type(String),
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum List {
        Names(Vec<String>),
        Objects(Vec<Named>),
    }

    Ok(Some(match List::deserialize(input)? {
        List::Names(names) => names,
        List::Objects(objects) => objects.into_iter().map(|Named::Type(name)| name).collect(),
    }))
}

// Even empty scrapeOptions require a web-only search. Only an explicit
// Markdown request should invoke scrape_page and its permission check.
#[derive(Default, PartialEq)]
enum SearchScrape {
    #[default]
    Omitted,
    NoFormats,
    Markdown,
}

fn search_scrape<'de, D: serde::Deserializer<'de>>(input: D) -> Result<SearchScrape, D::Error> {
    #[derive(Deserialize, Default)]
    #[serde(default, rename_all = "camelCase", deny_unknown_fields)]
    struct Options {
        #[serde(deserialize_with = "search_names")]
        formats: Option<Vec<String>>,
        wait_for: u32,
        #[serde(rename = "skipTlsVerification")]
        _skip_tls_verification: pages::SdkDefault<false>,
        #[serde(rename = "onlyMainContent")]
        _only_main_content: pages::SdkDefault<true>,
        // Use the shared SDK defaults and action checks. The search-specific
        // fields above reject null and distinguish an empty format list.
        #[serde(flatten)]
        page: pages::Options,
    }

    let opts = Options::deserialize(input)?;
    match (
        opts.wait_for,
        opts.page.markdown_only(),
        opts.formats.as_deref().unwrap_or_default(),
    ) {
        (0, true, []) => Ok(SearchScrape::NoFormats),
        (0, true, [format]) if format == "markdown" => Ok(SearchScrape::Markdown),
        _ => Err(serde::de::Error::custom(
            "Search supports Markdown extraction only",
        )),
    }
}

fn search_timeout<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<NonZeroU32>, D::Error> {
    let ms = NonZeroU32::deserialize(input)?;
    if ms.get() > 300_000 {
        return Err(serde::de::Error::custom("timeout cannot exceed 300000ms"));
    }
    Ok(Some(ms))
}

// A derived struct also accepts positional arrays. Require a named object
// and keep the original entries so serde can still reject duplicate keys.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Visitor<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Visitor<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a request object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        input.deserialize_map(Visitor(std::marker::PhantomData))
    }
}

async fn search(session: Session, body: Result<Json<Object<SearchBody>>, JsonRejection>) -> Answer {
    let Json(Object(SearchBody(input))) = body?;
    with_timeout(
        session.started,
        input.timeout,
        "Search timed out",
        search_results(session, input),
    )
    .await
}

async fn search_results(session: Session, input: Search) -> Answer {
    let exchange = input.wants_exchange();
    let language = match input.country {
        None => input.lang.unwrap_or_default(),
        Some(country) => {
            let lang = input.lang.unwrap_or_else(|| "en".into());
            if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(invalid("country must be a two-letter code"));
            }
            format!("{lang}-{country}")
        }
    };
    let limit = input.limit.unwrap_or(10);
    let filtered = [&input.include_domains, &input.exclude_domains]
        .iter()
        .any(|domains| domains.as_ref().is_some_and(|names| !names.is_empty()));
    let args = json!({
        "query":input.query, "limit":limit,
        "mode":input.mode.unwrap_or_default(),
        "language":language,
        "include_domains":input.include_domains.unwrap_or_default(),
        "exclude_domains":input.exclude_domains.unwrap_or_default(),
    });
    let sources = input.sources.unwrap_or_else(|| vec!["web".into()]);
    let count = if exchange { 2..=4 } else { 1..=3 };
    if !count.contains(&sources.len()) {
        return Err(invalid("Expected one to three sources"));
    }
    let offered = sources.iter().filter(|name| *name != "alexandria");
    if input.scrape_options != SearchScrape::Omitted && !offered.eq(["web"]) {
        return Err(invalid("scrapeOptions requires web as the sole source"));
    }
    let mut searches = Vec::with_capacity(sources.len());
    for (i, source) in sources.iter().enumerate() {
        if exchange && sources[..i].contains(source) {
            return Err(invalid("Duplicate search source"));
        }
        let tool = match source.as_str() {
            "web" => "search",
            "news" => "search_news",
            "images" => "search_images",
            "alexandria" => continue,
            _ => return Err(invalid("Supported sources are web, images and news")),
        };
        searches.push((source, tool));
    }
    // A denied later tool must not send the query to an earlier engine.
    for (_, tool) in &searches {
        session.client.require_tool(tool)?;
    }
    let scrape_tool = (input.scrape_options == SearchScrape::Markdown).then_some("scrape_page");
    if let Some(tool) = scrape_tool {
        session.client.require_tool(tool)?;
    }
    let recent = match input.tbs {
        None => None,
        Some(range) => {
            let web_only = searches.iter().all(|(source, _)| *source == "web");
            if !web_only || filtered || input.scrape_options != SearchScrape::Omitted {
                return Err(invalid(
                    "tbs supports web results without scrapeOptions or domain filters",
                ));
            }
            // A search pinned to local data must never leave this server.
            let fallback = match session
                .client
                .validate_search(args.clone())
                .map_err(invalid)?
            {
                SearchMode::Auto => true,
                SearchMode::ExternalOnly => false,
                _ => return Err(invalid("tbs requires auto or external mode")),
            };
            Some((range, fallback))
        }
    };
    // Only the client knows whether it added Alexandria implicitly.
    if exchange {
        if input.origin.malformed || input.integration.malformed {
            return Err(invalid("Expected string origin and integration"));
        }
        session.client.validate_search(args).map_err(invalid)?;
        return Err(Error(
            StatusCode::FORBIDDEN,
            "Exchange is not enabled for this team.".into(),
        ));
    }
    if let Some((range, fallback)) = recent {
        let started = std::time::Instant::now();
        let hits = recent::search(&input.query, &language, range, limit).await;
        session.client.record_search(started.elapsed());
        let hits = hits?;
        return Ok(Json(json!({
            "success":true,"data":{"web":hits},"creditsUsed":0,"id":request_id()?,"fallbackUsed":fallback
        })));
    }
    let mut data = json!({});
    let mut fallback = false;
    for (source, tool) in searches {
        let result = session.call(tool, args.clone()).await?;
        fallback |= result["fallback_used"] == true;
        let hits = result["results"]
            .as_array()
            .ok_or_else(|| invalid("Missing search results"))?;
        let mut items = Vec::new();
        for hit in hits {
            let mut item = json!({
                "url":hit["url"],"title":hit["title"],"description":hit["snippet"],"position":hit["rank"]
            });
            if let Some(tool) = scrape_tool {
                let page = session
                    .call(tool, json!({"url":hit["url"],"max_chars":20000}))
                    .await?;
                item["markdown"] = page["markdown"].clone();
            }
            items.push(item);
        }
        data[source] = Value::Array(items);
    }
    Ok(Json(
        json!({"success":true,"data":data,"creditsUsed":0,"id":request_id()?,"fallbackUsed":fallback}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Extract {
    urls: Vec<String>,
    prompt: String,
    schema: Value,
    #[serde(rename = "showSources")]
    show_sources: Option<bool>,
    webhook: Option<Webhook>,
}

async fn extract(
    session: Session,
    Input {
        data: input,
        python_sdk,
    }: Input<Extract>,
) -> Answer {
    let destination = session.receiver(input.webhook)?;
    let result = session
        .call(
            "extract_llm",
            json!({"urls":input.urls,"prompt":input.prompt,"schema":input.schema}),
        )
        .await?;
    let mut reply = json!({"success":true,"status":"completed","data":result["data"],"truncated":result["truncated"]});
    if input.show_sources != Some(false) {
        reply["sources"] = if python_sdk || input.show_sources == Some(true) {
            json!({"urls":result["sources"]})
        } else {
            result["sources"].clone()
        };
    }
    completed(&mut reply, destination, Completion::Extract).await?;
    Ok(Json(reply))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Agent {
    urls: [String; 1],
    prompt: String,
    max_steps: Option<usize>,
    webhook: Option<Webhook>,
}

async fn agent(session: Session, Input { data: input, .. }: Input<Agent>) -> Answer {
    let destination = session.receiver(input.webhook)?;
    let mut args = json!({"url":input.urls[0],"goal":input.prompt});
    if let Some(limit) = input.max_steps {
        args["max_steps"] = json!(limit);
    }
    let result = session.call("browser_agent", args).await?;
    let verified = result["status"] == "completed";
    let mut reply = json!({"success":true, "data":result,
                           "status":if verified {"completed"} else {"failed"}});
    if verified {
        completed(&mut reply, destination, Completion::Agent).await?;
    }
    Ok(Json(reply))
}
