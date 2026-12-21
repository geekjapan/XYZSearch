// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use axum::extract::{OriginalUri, Path, Query, rejection::QueryRejection};
use chrono::{DateTime, SecondsFormat, Utc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Crawl {
    url: String,
    webhook: Option<Webhook>,
    // These keys are emitted by firecrawl-py even when omitted by the user.
    // Reject opt-outs explicitly so adding SDK support cannot widen a crawl.
    #[serde(default, rename = "allowExternalLinks")]
    _external: pages::SdkDefault<false>,
    #[serde(default, rename = "allowSubdomains")]
    _subdomains: pages::SdkDefault<false>,
    #[serde(default, rename = "crawlEntireDomain")]
    _domain: pages::SdkDefault<false>,
    #[serde(default, rename = "ignoreRobotsTxt")]
    _ignore_robots: pages::SdkDefault<false>,
    #[serde(default, rename = "deduplicateSimilarURLs")]
    _dedup: pages::SdkDefault<true>,
    #[serde(default, rename = "ignoreQueryParameters")]
    _ignore_query: pages::SdkDefault<false>,
    #[serde(default, rename = "regexOnFullURL")]
    _full_url: pages::SdkDefault<false>,
    #[serde(default, rename = "zeroDataRetention")]
    _zero_retention: pages::SdkDefault<false>,
    limit: Option<usize>,
    #[serde(alias = "maxDepth")]
    max_discovery_depth: Option<usize>,
    #[serde(default)]
    include_paths: Vec<String>,
    #[serde(default)]
    scrape_options: pages::Options,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    urls: Vec<String>,
    webhook: Option<Webhook>,
    #[serde(flatten)]
    options: pages::Options,
}

async fn start(
    session: Session,
    path: &str,
    name: &str,
    args: Value,
    options: pages::Options,
) -> Answer {
    if !options.markdown_only() {
        return Err(invalid("Jobs support Markdown output without actions"));
    }
    let result = session.call(name, args).await?;
    let id = result["job_id"]
        .as_str()
        .ok_or_else(|| invalid("Missing job id"))?;
    Ok(Json(
        json!({"success":true,"id":id,"url":format!("{}/v2/{path}/{id}",session.base)}),
    ))
}

pub(super) async fn crawl(session: Session, Input { data: input, .. }: Input<Crawl>) -> Answer {
    let notify = session.receiver(input.webhook)?.is_some();
    let args = json!({"url":input.url,"notify":notify,"max_pages":input.limit.unwrap_or(100),
        "max_depth":input.max_discovery_depth.unwrap_or(5),"include_paths":input.include_paths});
    start(session, "crawl", "crawl_site", args, input.scrape_options).await
}

pub(super) async fn batch(session: Session, Input { data: input, .. }: Input<Batch>) -> Answer {
    let notify = session.receiver(input.webhook)?.is_some();
    start(
        session,
        "batch/scrape",
        "batch_scrape",
        json!({"urls":input.urls,"notify":notify}),
        input.options,
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pagination {
    #[serde(default)]
    skip: usize,
    limit: Option<usize>,
}

fn add_timing(body: &mut Value, job: &Value, status: &str) {
    let timestamp = |key: &str| job[key].as_i64().and_then(DateTime::from_timestamp_millis);
    let Some(created) = timestamp("created_at_ms") else {
        return;
    };
    body["createdAt"] = json!(created.to_rfc3339_opts(SecondsFormat::Millis, true));
    let end = if status == "scraping" {
        Utc::now()
    } else if let Some(completed) = timestamp("completed_at_ms") {
        body["completedAt"] = json!(completed.to_rfc3339_opts(SecondsFormat::Millis, true));
        completed
    } else {
        return;
    };
    body["duration"] = json!((end - created).num_milliseconds().max(0) as f64 / 1000.0);
}

pub(super) async fn status(
    session: Session,
    Path(id): Path<String>,
    OriginalUri(uri): OriginalUri,
    query: Result<Query<Pagination>, QueryRejection>,
) -> Answer {
    let Query(page) = query.map_err(|e| invalid(e.body_text()))?;
    let limit = page.limit.unwrap_or(10);
    if !(1..=100).contains(&limit) {
        return Err(invalid("limit must be in 1..100"));
    }
    let job = session.call("get_job_status", json!({"job_id":id})).await?;
    let total = job["processed"]
        .as_u64()
        .ok_or_else(|| invalid("Missing job count"))? as usize;
    let errors = job["errors"].as_u64().unwrap_or(0) as usize;
    let status = match job["status"].as_str() {
        Some("queued" | "running") => "scraping",
        Some("completed" | "partially_completed") => "completed",
        Some("cancelled") => "cancelled",
        _ => "failed",
    };
    let mut docs = Vec::new();
    let end = page.skip.saturating_add(limit).min(total);
    for cursor in page.skip..end {
        let mut result = session
            .call("get_job_results", json!({"job_id":id,"cursor":cursor}))
            .await?;
        docs.push(pages::document(result["page"].take()));
    }
    let expires = job["expires_at_ms"]
        .as_i64()
        .and_then(DateTime::from_timestamp_millis)
        .map(|date| date.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(|| "9999-12-31T23:59:59Z".into());
    let mut body = json!({"success":status!="failed","status":status,"total":total,
        "completed":total.saturating_sub(errors),"creditsUsed":0,"expiresAt":expires,"data":docs});
    add_timing(&mut body, &job, status);
    if end < total {
        body["next"] = json!(format!(
            "{}{}?skip={end}&limit={limit}",
            session.base,
            uri.path()
        ));
    }
    if status == "failed" {
        body["error"] = json!("Job failed or paused. Inspect get_job_status.");
    }
    if errors > 0 {
        body["warning"] = json!(format!("{errors} pages failed"));
    }
    Ok(Json(body))
}

pub(super) async fn cancel(session: Session, Path(id): Path<String>) -> Answer {
    let result = session.call("cancel_job", json!({"job_id":id})).await?;
    // The SDK accepts a cancellation only when this field is present. The
    // worker still finishes the in-flight page before it observes the marker.
    let status = match result["status"].as_str() {
        Some("running" | "queued" | "cancelled") => "cancelled",
        Some("completed" | "partially_completed") => "completed",
        _ => "failed",
    };
    Ok(Json(json!({"success":true, "status":status})))
}
