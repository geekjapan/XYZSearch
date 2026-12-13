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

    #[tokio::test]
    async fn search_firecrawl_sends_only_selected_locale_fields_and_remembers_web_results() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let article = format!("http://example.com:{}/page", addr.port());
        let url = article.clone();
        let search = move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer test-key");
            tx.send(body).unwrap();
            axum::Json(json!({"success":true,"data":{"web":[
                {"url":"http://127.0.0.1/"},
                {"url":"javascript:alert(1)"},
                {"url":url,"title":"Page title","description":"Page summary"}
            ]}}))
        };
        let app = Router::new().route("/v2/search", post(search)).route(
            "/page",
            get(|| async { axum::response::Html("<article>Example page</article>") }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let searcher = Searcher::new(crate::settings::Settings::defaults()).unwrap();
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
