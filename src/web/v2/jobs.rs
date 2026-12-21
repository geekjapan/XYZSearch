// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use axum::extract::{OriginalUri, Path, Query, rejection::QueryRejection};
use chrono::{DateTime, SecondsFormat, Utc};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Crawl {
    url: String,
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

pub(super) async fn crawl(session: Session, Input(input): Input<Crawl>) -> Answer {
    let args = json!({"url":input.url,"max_pages":input.limit.unwrap_or(100),
        "max_depth":input.max_discovery_depth.unwrap_or(5),"include_paths":input.include_paths});
    start(session, "crawl", "crawl_site", args, input.scrape_options).await
}

pub(super) async fn batch(session: Session, Input(input): Input<Batch>) -> Answer {
    start(
        session,
        "batch/scrape",
        "batch_scrape",
        json!({"urls":input.urls}),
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
    // A local checkpoint remains available until its operator removes it.
    let mut body = json!({"success":status!="failed","status":status,"total":total,
        "completed":total.saturating_sub(errors),"creditsUsed":0,"expiresAt":"9999-12-31T23:59:59Z","data":docs});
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
    session.call("cancel_job", json!({"job_id":id})).await?;
    Ok(Json(json!({"success":true})))
}
