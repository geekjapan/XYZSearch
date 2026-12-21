// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;

#[derive(Clone)]
pub(super) struct Endpoint {
    base: String,
    key: Option<String>,
}

impl Endpoint {
    pub(super) fn configured() -> Option<Self> {
        Some(Self {
            base: std::env::var("FIRECRAWL_URL")
                .ok()
                .filter(|url| !url.is_empty())?,
            key: std::env::var("FIRECRAWL_API_KEY")
                .ok()
                .filter(|key| !key.is_empty()),
        })
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FirecrawlSearch {
    /// This query is sent to the configured Firecrawl service.
    #[schemars(length(min = 1, max = 1024))]
    query: String,
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 10))]
    limit: usize,
    /// Two-letter language, e.g. ja or en. Overrides inference.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    lang: String,
    /// Two-letter region, e.g. JP or US. Overrides inference.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    country: String,
    /// Fill missing locale fields from the query. Disable to send only explicit fields.
    #[serde(default = "auto_locale", skip_serializing)]
    #[schemars(!skip_serializing)]
    auto_locale: bool,
}

fn auto_locale() -> bool {
    true
}

fn inferred_language(query: &str) -> &'static str {
    let mut kana = false;
    let mut han = 0;
    let mut latin = 0;
    for c in query.chars().filter(|c| c.is_alphabetic()) {
        match c as u32 {
            0x3040..=0x30ff | 0xff66..=0xff9d => kana = true,
            0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff => han += 1,
            _ if c.is_ascii_alphabetic() => latin += 1,
            _ => return "",
        }
    }
    if kana || han >= 2 {
        "ja"
    } else if han == 0 && latin >= 2 {
        "en"
    } else {
        ""
    }
}

impl FirecrawlSearch {
    fn prepare(&mut self) -> Result<(), String> {
        if self.query.trim().is_empty() || self.query.chars().count() > 1024 {
            return Err("query must contain 1 to 1024 characters".into());
        }
        if !(1..=MAX_LIMIT).contains(&self.limit) {
            return Err(format!("limit must be between 1 and {MAX_LIMIT}"));
        }
        for code in [&self.lang, &self.country] {
            if !code.is_empty()
                && (code.len() != 2 || !code.bytes().all(|c| c.is_ascii_alphabetic()))
            {
                return Err("lang and country must be two-letter codes".into());
            }
        }
        self.lang.make_ascii_lowercase();
        self.country.make_ascii_uppercase();
        if self.auto_locale && self.lang.is_empty() {
            self.lang = inferred_language(&self.query).into();
        }
        if self.auto_locale && self.country.is_empty() {
            self.country = match self.lang.as_str() {
                "en" => "US",
                "ja" => "JP",
                _ => "",
            }
            .into();
        }
        Ok(())
    }
}

#[derive(Serialize, JsonSchema)]
struct Hit {
    url: String,
    title: String,
    snippet: String,
}

#[derive(Serialize, JsonSchema)]
struct Output {
    query: String,
    lang: String,
    country: String,
    results: Vec<Hit>,
    truncated: bool,
    note: String,
}

impl Endpoint {
    async fn search(&self, args: &FirecrawlSearch) -> Result<serde_json::Value, String> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| "Firecrawl client unavailable")?;
        let mut request = client
            .post(format!("{}/v2/search", self.base.trim_end_matches('/')))
            .header("x-xyzsearch-firecrawl", "1")
            .json(args);
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| "Firecrawl search request failed")?;
        if !response.status().is_success() {
            return Err(format!(
                "Firecrawl search returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Firecrawl response interrupted")?
        {
            if bytes.len() + chunk.len() > 1_048_576 {
                return Err("Firecrawl response too large".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid Firecrawl response")?;
        if reply["success"] != true || !reply["data"].is_object() {
            return Err("Firecrawl search failed".into());
        }
        Ok(reply)
    }
}

#[tool_router(router=firecrawl_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Explicitly send a query to the configured Firecrawl v2 search API. Uses ja/JP or en/US when inferred. This bypasses the local-first search policy.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_firecrawl(
        &self,
        Parameters(mut args): Parameters<FirecrawlSearch>,
    ) -> Result<Json<Output>, String> {
        args.prepare()?;
        let service = self
            .firecrawl
            .as_ref()
            .ok_or("Set FIRECRAWL_URL for search_firecrawl")?;
        let reply = service.search(&args).await?;
        let mut output = Output {
            query: args.query,
            lang: args.lang,
            country: args.country,
            results: Vec::new(),
            truncated: false,
            note: UNTRUSTED.into(),
        };
        for hit in reply["data"]["web"].as_array().into_iter().flatten() {
            if output.results.len() == args.limit {
                output.truncated = true;
                break;
            }
            let Some(url) = hit["url"].as_str().and_then(|s| url::Url::parse(s).ok()) else {
                continue;
            };
            if !crate::fetch::is_fetchable(&url)
                || !url.username().is_empty()
                || url.password().is_some()
                || url.as_str().len() > 4096
            {
                continue;
            }
            let (title, cut_title) = truncate_chars(hit["title"].as_str().unwrap_or_default(), 180);
            let (snippet, cut_snippet) = truncate_chars(
                hit["description"].as_str().unwrap_or_default(),
                SNIPPET_CHARS,
            );
            output.truncated |= cut_title || cut_snippet;
            output.results.push(Hit {
                url: url.into(),
                title,
                snippet,
            });
            if serde_json::to_vec(&output)
                .map_err(|_| "Firecrawl result serialization failed")?
                .len()
                > DEFAULT_PAYLOAD_BYTES
            {
                output.results.pop();
                output.truncated = true;
                break;
            }
        }
        self.remember(output.results.iter().map(|hit| hit.url.clone()));
        Ok(Json(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        http::HeaderMap,
        routing::{get, post},
    };
    use rmcp::model::CallToolRequestParams;
    use serde_json::{Value, json};

    #[test]
    fn firecrawl_search_profiles_advertise_auto_locale() {
        for profile in ["essential", "crawler", "research", "full", "search"] {
            let tool = McpServer::profile_router(profile)
                .unwrap()
                .list_all()
                .into_iter()
                .find(|tool| tool.name == "search_firecrawl");
            assert_eq!(tool.is_some(), matches!(profile, "full" | "search"));
            if let Some(tool) = tool {
                let input = &tool.input_schema["properties"];
                assert_eq!(input["auto_locale"]["type"], "boolean", "{input}");
                assert_eq!(input["auto_locale"]["default"], true, "{input}");
            }
        }
    }

    #[tokio::test]
    async fn firecrawl_rejects_redirects_and_oversize_responses_without_returning_the_body() {
        use axum::response::Redirect;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route(
                "/redirect/v2/search",
                post(|| async { Redirect::temporary("/big/v2/search") }),
            )
            .route(
                "/big/v2/search",
                post(|| async { "private".repeat(160_000) }),
            )
            .route(
                "/error/v2/search",
                post(|| async { axum::Json(json!({"success":false,"error":"private"})) }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let args = serde_json::from_value(json!({"query":"Rust"})).unwrap();
        for (path, expected) in [
            ("redirect", "Firecrawl search returned HTTP 307"),
            ("big", "Firecrawl response too large"),
            ("error", "Firecrawl search failed"),
        ] {
            let service = Endpoint {
                base: format!("http://{addr}/{path}"),
                key: None,
            };
            assert_eq!(service.search(&args).await.unwrap_err(), expected);
        }
    }

    #[tokio::test]
    async fn search_firecrawl_sends_only_selected_locale_fields_and_remembers_web_results() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let article = format!("http://example.com:{}/page", addr.port());
        let url = article.clone();
        let search = move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer test-key");
            assert_eq!(headers["x-xyzsearch-firecrawl"], "1");
            tx.send(body).unwrap();
            axum::Json(json!({"success":true,"data":{"web":[
                {"url":"http://127.0.0.1/"},
                {"url":"https://secret@example.com/private"},
                {"url":"javascript:alert(1)"},
                {"url":url,"title":"Page title","description":"Page summary"}
            ]}}))
        };
        let app = Router::new().route("/v2/search", post(search)).route(
            "/page",
            get(|| async { axum::response::Html("<article>Example page</article>") }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let index = crate::localindex::LocalIndex::open_for_write(dir.path()).unwrap();
        index
            .add(&crate::localindex::Page {
                url: "https://local.example/rust",
                title: "Rust",
                body: "Rust reference",
                lang: "en",
                snippet: "",
            })
            .unwrap();
        index.commit().unwrap();
        drop(index);
        let mut settings = crate::settings::Settings::defaults();
        settings.search.local_index_path = dir.path().to_string_lossy().into_owned();
        let searcher = Searcher::new(settings).unwrap();
        let mut server =
            McpServer::with_page_overrides(Arc::new(searcher), &[("example.com".into(), addr)])
                .unwrap();
        server.direct = false;
        server.tool_router = McpServer::profile_router("search").unwrap();
        server.firecrawl = Some(Endpoint {
            base: format!("http://{addr}/"),
            key: Some("test-key".into()),
        });
        let (input, output) = tokio::io::duplex(65536);
        tokio::spawn(async move { server.serve(input).await.unwrap().waiting().await.unwrap() });
        let client = ().serve(output).await.unwrap();
        let call = |name: &'static str, args: Value| {
            client.call_tool(
                CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone()),
            )
        };
        let local = call("search", json!({"query":"Rust","mode":"local"}))
            .await
            .unwrap();
        assert_ne!(local.is_error, Some(true), "{local:?}");
        assert_eq!(
            local.structured_content.unwrap()["results"][0]["url"],
            "https://local.example/rust"
        );
        assert!(rx.try_recv().is_err());
        for (args, lang, country) in [
            (json!({"query":"Python チュートリアル"}), "ja", "JP"),
            (json!({"query":"The Rust Programming Language"}), "en", "US"),
            (json!({"query":"JavaScript ガイド"}), "ja", "JP"),
            (
                json!({"query":"Information retrieval Wikipedia"}),
                "en",
                "US",
            ),
            (json!({"query":"Rust プログラミング言語"}), "ja", "JP"),
            (json!({"query":"Python tutorial"}), "en", "US"),
            (json!({"query":"情報検索 Wikipedia"}), "ja", "JP"),
            (json!({"query":"JavaScript Guide"}), "en", "US"),
            (json!({"query":"Docker Compose 入門"}), "ja", "JP"),
            (json!({"query":"Kubernetes documentation"}), "en", "US"),
            (json!({"query":"語 Rust"}), "", ""),
            (json!({"query":"123 !?"}), "", ""),
            (json!({"query":"English","auto_locale":false}), "", ""),
            (json!({"query":"Rust","lang":"JA"}), "ja", "JP"),
            (
                json!({"query":"日本語","lang":"en","country":"gb"}),
                "en",
                "GB",
            ),
            (
                json!({"query":"Rust","country":"CA","auto_locale":false}),
                "",
                "CA",
            ),
        ] {
            let result = call("search_firecrawl", args.clone()).await.unwrap();
            assert_ne!(result.is_error, Some(true), "{result:?}");
            let reply = result.structured_content.unwrap();
            let mut expected = json!({"query":args["query"],"limit":5});
            if !lang.is_empty() {
                expected["lang"] = json!(lang);
            }
            if !country.is_empty() {
                expected["country"] = json!(country);
            }
            assert_eq!(rx.try_recv().unwrap(), expected);
            assert_eq!(reply["lang"], lang);
            assert_eq!(reply["country"], country);
            assert_eq!(
                reply["results"],
                json!([{"url":article,"title":"Page title","snippet":"Page summary"}])
            );
        }
        let page = call("read_page", json!({"url":article})).await.unwrap();
        assert_eq!(page.structured_content.unwrap()["text"], "Example page");
        client.cancel().await.unwrap();
    }
}
