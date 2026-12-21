// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use axum::extract::Path;

// firecrawl-py 4.63 sends these defaults even for a plain Markdown scrape.
// They select our existing behavior, not an ad blocker or image filter.
#[derive(Default)]
pub(super) struct SdkDefault<const VALUE: bool>;

impl<'de, const VALUE: bool> Deserialize<'de> for SdkDefault<VALUE> {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        if bool::deserialize(input)? == VALUE {
            Ok(Self)
        } else {
            Err(serde::de::Error::custom(
                "Unsupported non-default scrape option",
            ))
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Options {
    formats: Option<Vec<String>>,
    #[serde(default)]
    actions: Vec<Value>,
    wait_for: Option<u32>,
    only_main_content: Option<bool>,
    #[serde(default, rename = "blockAds")]
    _block_ads: SdkDefault<true>,
    #[serde(default, rename = "removeBase64Images")]
    _remove_base64_images: SdkDefault<true>,
    #[serde(default, rename = "fastMode")]
    _fast_mode: SdkDefault<false>,
    #[serde(default, rename = "mobile")]
    _mobile: SdkDefault<false>,
    // Scrapes always fetch fresh, regardless of the permitted cache age.
    #[serde(default, rename = "maxAge")]
    _max_age: u64,
    #[serde(default, rename = "storeInCache")]
    _store_in_cache: bool,
}

impl Options {
    pub(super) fn markdown_only(&self) -> bool {
        self.formats
            .as_ref()
            .is_none_or(|f| f.len() == 1 && f[0] == "markdown")
            && self.actions.is_empty()
            && self.wait_for.is_none()
            && self.only_main_content != Some(false)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Scrape {
    url: String,
    timeout: Option<NonZeroU32>,
    #[serde(default)]
    skip_tls_verification: bool,
    #[serde(default)]
    keep_session: bool,
    accessibility: Option<Value>,
    #[serde(flatten)]
    options: Options,
}

pub(super) fn document(mut page: Value) -> Value {
    let mut metadata = json!({"sourceURL":page["url"],"url":page["url"]});
    if let Some(http) = page.get_mut("http") {
        metadata["statusCode"] = http["status_code"].take();
        if !http["content_type"].is_null() {
            metadata["contentType"] = http["content_type"].take();
        }
    }
    if !page["body_source"].is_null() {
        metadata["bodySource"] = page["body_source"].take();
    }
    if !page["error_kind"].is_null() {
        metadata["errorKind"] = page["error_kind"].take();
    }
    if !page["retry_after_secs"].is_null() {
        metadata["retryAfterSeconds"] = page["retry_after_secs"].take();
    }
    for key in [
        "title",
        "visibility",
        "description",
        "language",
        "canonical",
        "author",
        "error",
        "duplicate_of",
        "truncated",
    ] {
        if !page[key].is_null() {
            metadata[key] = page[key].take();
        }
    }
    let mut doc = json!({"metadata":metadata});
    for key in ["markdown", "links", "controls", "accessibility"] {
        if !page[key].is_null() {
            doc[key] = page[key].take();
        }
    }
    doc
}

pub(super) async fn scrape(session: Session, Input { data: input, .. }: Input<Scrape>) -> Answer {
    if input.skip_tls_verification {
        return Err(invalid("TLS certificate verification is required"));
    }
    with_timeout(
        session.started,
        input.timeout,
        "Scrape timed out",
        scrape_document(session, input),
    )
    .await
}

async fn scrape_document(session: Session, input: Scrape) -> Answer {
    let url = input.url;
    let mut options = input.options;
    options.wait_for = options.wait_for.filter(|&ms| ms > 0);
    if input.keep_session {
        if !options.markdown_only() {
            return Err(invalid(
                "keepSession requires Markdown and no initial actions",
            ));
        }
        let page = session
            .call("browser_create", browser_args(url, input.accessibility))
            .await?;
        let id = page["session_id"].clone();
        let mut data = document(page);
        data["metadata"]["scrapeId"] = id.clone();
        return Ok(Json(json!({"success":true,"data":data,"scrape_id":id})));
    }
    if input.accessibility.is_some() {
        return Err(invalid("accessibility requires keepSession"));
    }
    if let Some(ms) = options.wait_for {
        options
            .actions
            .push(json!({"type":"wait", "milliseconds":ms}));
    }
    let formats = options.formats.unwrap_or_else(|| vec!["markdown".into()]);
    if formats.is_empty()
        || formats.len() > 5
        || options.only_main_content == Some(false) && formats.iter().any(|f| f == "markdown")
    {
        return Err(invalid(
            "Supply 1-5 formats. Use rawHtml for the full page source.",
        ));
    }
    let mut fields = Vec::new();
    let mut screenshot = false;
    for format in &formats {
        match format.as_str() {
            "markdown" | "links" => fields.push(format.as_str()),
            "rawHtml" | "html" => fields.push("raw"),
            "screenshot" => screenshot = true,
            _ => return Err(invalid(format!("Unsupported format: {format}"))),
        }
    }
    if screenshot && !options.actions.is_empty() {
        return Err(invalid("Screenshot does not share the actions session"));
    }
    let mut data = if fields.is_empty() {
        json!({"metadata":{"sourceURL":url,"url":url}})
    } else {
        if screenshot {
            session.client.require_tool("get_screenshot")?;
        }
        let mut args = json!({"url":url,"formats":fields.join(","),"max_chars":20000});
        if !options.actions.is_empty() {
            args["actions"] = Value::Array(options.actions);
        }
        let mut page = session.call("scrape_page", args).await?;
        let raw = page["raw"].take();
        let mut data = document(page);
        if !raw.is_null() {
            for format in formats
                .iter()
                .filter(|f| matches!(f.as_str(), "rawHtml" | "html"))
            {
                data[format] = raw.clone();
            }
        }
        data
    };
    if screenshot {
        let result = session.call("get_screenshot", json!({"url":url})).await?;
        data["screenshot"] = result["data"][0]["screenshot"].clone();
    }
    data["metadata"]["scrapeId"] = request_id()?.into();
    Ok(Json(json!({"success":true,"data":data})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Map {
    url: String,
    limit: Option<usize>,
    search: Option<String>,
    sitemap: Option<String>,
    include_subdomains: Option<bool>,
    #[serde(default, rename = "ignoreQueryParameters")]
    _ignore_query_parameters: SdkDefault<false>,
    mode: Option<String>,
    search_results: Option<bool>,
    links: Option<bool>,
    #[serde(rename = "origin")]
    _origin: Option<serde::de::IgnoredAny>,
    #[serde(rename = "integration")]
    _integration: Option<serde::de::IgnoredAny>,
}

pub(super) async fn map(
    session: Session,
    body: Result<Json<Object<Map>>, JsonRejection>,
) -> Answer {
    let Json(Object(input)) = body.map_err(|err| Error(err.status(), err.body_text()))?;
    let mut args = json!({"url":input.url,"limit":input.limit.unwrap_or(200),"search":input.search,
        "sitemap":input.sitemap,"include_subdomains":input.include_subdomains,
        "mode":input.mode,"links":input.links,"search_results":input.search_results});
    args.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    let result = session.call("map_site", args).await?;
    let map = &result["data"][0];
    let urls = map["urls"]
        .as_array()
        .ok_or_else(|| invalid("Map unavailable"))?;
    let links: Vec<_> = urls.iter().map(|link| json!({"url":link["url"]})).collect();
    Ok(Json(
        json!({"success":true,"id":request_id()?,"links":links,"truncated":map["truncated"],"errors":map["errors"]}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Create {
    accessibility: Option<Value>,
    url: String,
}

fn browser_args(url: String, accessibility: Option<Value>) -> Value {
    let mut args = json!({"url":url});
    if let Some(options) = accessibility {
        args["accessibility"] = options;
    }
    args
}

pub(super) async fn create(session: Session, Input { data: input, .. }: Input<Create>) -> Answer {
    let data = session
        .call(
            "browser_create",
            browser_args(input.url, input.accessibility),
        )
        .await?;
    Ok(Json(
        json!({"success":true,"id":data["session_id"],"data":data}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Execute {
    accessibility: Option<Value>,
    actions: Vec<Value>,
}

pub(super) async fn execute(
    session: Session,
    Path(id): Path<String>,
    Input { data: input, .. }: Input<Execute>,
) -> Answer {
    let mut args = json!({"session_id":id,"actions":input.actions});
    if let Some(options) = input.accessibility {
        args["accessibility"] = options;
    }
    let data = session.call("interact", args).await?;
    Ok(Json(
        json!({"success":true,"id":id,"data":data,"output":data["markdown"]}),
    ))
}

pub(super) async fn close(session: Session, Path(id): Path<String>) -> Answer {
    let data = session
        .call("browser_close", json!({"session_id":id}))
        .await?;
    Ok(Json(json!({"success":true,"id":id,"data":data})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_sessions_accept_the_same_scoped_request_on_all_v2_routes() {
        let options = json!({"scope":"#panel","diff":true});
        let url = "https://example.org/";
        assert!(
            serde_json::from_value::<Create>(json!({"url":url, "accessibility":options})).is_ok()
        );
        assert!(
            serde_json::from_value::<Execute>(json!({"actions":[], "accessibility":options}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<Scrape>(
                json!({"url":url, "keepSession":true, "accessibility":options})
            )
            .is_ok()
        );
    }

    #[test]
    fn browser_document_preserves_requested_accessibility_alongside_controls() {
        let delta = json!({"mode":"diff","added":[],"changed":[],"removed":["0123456789abcdef01234567"],"truncated":false});
        let controls = json!([{"label":"Settings","selector":"button","kind":"button"}]);
        let doc = document(
            json!({"url":"https://example.org/","markdown":"Ready","accessibility":delta,"controls":controls}),
        );
        assert_eq!(doc["accessibility"], delta);
        assert_eq!(doc["controls"], controls);
        assert!(
            document(json!({"url":"https://example.org/"}))
                .get("accessibility")
                .is_none()
        );
    }
}
