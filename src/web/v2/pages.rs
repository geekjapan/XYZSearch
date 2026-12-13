// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use axum::extract::Path;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Options {
    formats: Option<Vec<String>>,
    #[serde(default)]
    actions: Vec<Value>,
    wait_for: Option<u32>,
    only_main_content: Option<bool>,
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
    #[serde(default)]
    keep_session: bool,
    #[serde(flatten)]
    options: Options,
}

pub(super) fn document(mut page: Value) -> Value {
    let mut metadata = json!({"sourceURL":page["url"],"url":page["url"]});
    for key in [
        "title",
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
    for key in ["markdown", "links", "controls"] {
        if !page[key].is_null() {
            doc[key] = page[key].take();
        }
    }
    doc
}

pub(super) async fn scrape(session: Session, Input(input): Input<Scrape>) -> Answer {
    let url = input.url;
    let mut options = input.options;
    if input.keep_session {
        if !options.markdown_only() {
            return Err(invalid(
                "keepSession requires Markdown and no initial actions",
            ));
        }
        let page = session.call("browser_create", json!({"url":url})).await?;
        let id = page["session_id"].clone();
        let mut data = document(page);
        data["metadata"]["scrapeId"] = id.clone();
        return Ok(Json(json!({"success":true,"data":data,"scrape_id":id})));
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
    mode: Option<String>,
    search_results: Option<bool>,
    links: Option<bool>,
}

pub(super) async fn map(session: Session, Input(input): Input<Map>) -> Answer {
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
    url: String,
}

pub(super) async fn create(session: Session, Input(input): Input<Create>) -> Answer {
    let data = session
        .call("browser_create", json!({"url":input.url}))
        .await?;
    Ok(Json(
        json!({"success":true,"id":data["session_id"],"data":data}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Execute {
    actions: Vec<Value>,
}

pub(super) async fn execute(
    session: Session,
    Path(id): Path<String>,
    Input(input): Input<Execute>,
) -> Answer {
    let data = session
        .call("interact", json!({"session_id":id,"actions":input.actions}))
        .await?;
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
