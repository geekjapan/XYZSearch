// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use std::collections::BTreeMap;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RowRequest {
    url: String,
    /// css or xpath
    syntax: String,
    /// Select row elements, e.g. table tr or //li.
    selector: String,
    /// Field names mapped to child element selectors. Start XPath fields with ./ or .//.
    fields: BTreeMap<String, String>,
    /// JSON Schema (draft 2020-12) for each row's values. Use {} to accept all.
    schema: serde_json::Value,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct Row {
    position: usize,
    values: BTreeMap<String, Option<String>>,
    valid: bool,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct Rows {
    rows: Vec<Row>,
    truncated: bool,
}

#[derive(Serialize, JsonSchema)]
struct RowAnswer {
    source_url: String,
    syntax: String,
    selector: String,
    #[serde(flatten)]
    result: Rows,
    warning: String,
}

#[tool_router(router=extraction_router,vis="pub(super)")]
impl McpServer {
    #[tool(
        description = "Extract up to 50 rows with the optional local extractor. Positions are 1-based selector matches. Missing fields are null. valid reports JSON Schema conformance.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn extract_rows(
        &self,
        Parameters(args): Parameters<RowRequest>,
    ) -> Result<Json<RowAnswer>, String> {
        if !self.can_fetch(&args.url) {
            return Err("extract_rows requires a URL from this session's search results or XYZ_ALLOW_FETCH=1".into());
        }
        let endpoint = std::env::var("XYZ_EXTRACTOR_URL").unwrap_or_default();
        if !matches!(
            endpoint.as_str(),
            "http://extractor:8090" | "http://127.0.0.1:8090"
        ) {
            return Err("Configure XYZ_EXTRACTOR_URL for the local extractor".into());
        }
        if !matches!(args.syntax.as_str(), "css" | "xpath")
            || !(1..=512).contains(&args.selector.len())
            || !(1..=20).contains(&args.fields.len())
            || args.fields.iter().any(|(name, expr)| {
                !(1..=64).contains(&name.len()) || !(1..=512).contains(&expr.len())
            })
            || !args.schema.is_object()
            || args.schema.to_string().len() > 16_384
        {
            return Err("Invalid extraction syntax, selector, fields or schema".into());
        }
        let (html, source_url) = self
            .pages
            .raw_resolved(&args.url, &Default::default())
            .await?;
        if html.len() > 2_000_000 {
            return Err("HTML exceeds the 2 MB extraction limit".into());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        let mut response = client
            .post(format!("{endpoint}/extract"))
            .json(&serde_json::json!({
                "html": html, "syntax": args.syntax, "selector": args.selector,
                "fields": args.fields, "schema": args.schema
            }))
            .send()
            .await
            .map_err(|_| "Local extractor unavailable or timed out")?;
        if !response.status().is_success() {
            return Err(format!(
                "Local extractor rejected selectors, schema or size ({})",
                response.status()
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Incomplete extraction response")?
        {
            if body.len() + chunk.len() > 120_000 {
                return Err("Extraction response too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Json(RowAnswer {
            source_url,
            syntax: args.syntax,
            selector: args.selector,
            result: serde_json::from_slice(&body).map_err(|_| "Invalid extraction response")?,
            warning: UNTRUSTED.into(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn extract_rows_checks_session_before_using_worker() {
        let searcher = Searcher::new(crate::settings::Settings::defaults()).unwrap();
        let server = McpServer::new(Arc::new(searcher)).unwrap();
        let request = RowRequest {
            url: "https://example.test/unseen".into(),
            syntax: "css".into(),
            selector: "li".into(),
            fields: BTreeMap::from([("name".into(), "a".into())]),
            schema: serde_json::json!({}),
        };
        let Err(message) = server.extract_rows(Parameters(request)).await else {
            panic!("unseen URL was accepted");
        };
        assert!(message.contains("session"), "{message}");
    }
}
