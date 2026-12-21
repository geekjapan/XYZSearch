// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use crate::network::{CappedReadError, read_capped_body};
use std::time::{Duration, Instant};

pub(super) struct Api<'a> {
    client: reqwest::Client,
    base: String,
    deadline: Instant,
    pub(super) provider: Provider,
    pub(super) stats: &'a mut Comparison,
}

impl McpServer {
    pub(super) fn api<'a>(
        &self,
        provider: Provider,
        stats: &'a mut Comparison,
    ) -> Result<Api<'a>, Reason> {
        let credentials = self.provider_access(provider)?;
        let (host, header) = match provider {
            Provider::Reddit => ("oauth.reddit.com", "authorization"),
            Provider::Youtube => ("www.googleapis.com", "x-goog-api-key"),
            Provider::X => ("api.x.com", "authorization"),
        };
        #[cfg(not(test))]
        let base = format!("https://{host}");
        #[cfg(test)]
        let base = format!(
            "{}/{host}",
            self.providers
                .origin
                .as_deref()
                .ok_or(Reason::ProviderUnavailable)?
        );
        let deadline = Instant::now() + Duration::from_secs(TIMEOUT_SECONDS);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(header, credentials.token.clone());
        let client = reqwest::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(credentials.user_agent.clone())
            .default_headers(headers)
            .build()
            .map_err(|_| Reason::ProviderUnavailable)?;
        Ok(Api {
            client,
            base,
            deadline,
            provider,
            stats,
        })
    }
}

impl Api<'_> {
    pub(super) async fn get(
        &mut self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Value, Reason> {
        let timeout = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(Reason::Timeout)?;
        let request = self
            .client
            .get(format!("{}{path}", self.base))
            .timeout(timeout)
            .query(params);
        *self.stats.requests.get_or_insert(0) += 1;
        let mut response = request.send().await.map_err(transport_failure)?;
        let status = response.status().as_u16();
        let headers = response.headers();
        self.stats.rate_limit_remaining = headers
            .get("x-rate-limit-remaining")
            .or_else(|| headers.get("x-ratelimit-remaining"))
            .and_then(|value| value.to_str().ok()?.trim_end_matches(".0").parse().ok());
        self.stats.retry_after_seconds = headers
            .get("retry-after")
            .and_then(|value| value.to_str().ok()?.parse().ok());
        let body = read_capped_body(&mut response, 1024 * 1024)
            .await
            .map_err(|err| match err {
                CappedReadError::TooLarge => Reason::ResponseTooLarge,
                CappedReadError::Transport(error) => transport_failure(error),
            })?;
        let data = serde_json::from_slice(&body);
        if status != 200 {
            let data = data.unwrap_or(Value::Null);
            if self.provider == Provider::Reddit && status == 403 && data["reason"] == "private" {
                return Err(Reason::Private);
            }
            return Err(failure(status, &data));
        }
        data.map_err(|_| Reason::InvalidResponse)
    }
}

fn transport_failure(error: reqwest::Error) -> Reason {
    if error.is_timeout() {
        Reason::Timeout
    } else {
        Reason::ProviderUnavailable
    }
}

fn failure(status: u16, data: &Value) -> Reason {
    let kind = data["type"].as_str().and_then(|t| t.rsplit('/').next());
    let reason = data["error"]["errors"][0]["reason"]
        .as_str()
        .or_else(|| data["error"]["details"][0]["reason"].as_str());
    match (status, kind, reason) {
        (401, _, _) | (_, _, Some("keyInvalid" | "API_KEY_INVALID" | "authError")) => {
            Reason::AuthenticationFailed
        }
        (402, _, _)
        | (_, Some("usage-capped" | "credits-depleted"), _)
        | (_, _, Some("quotaExceeded" | "dailyLimitExceeded" | "dailyLimitExceededUnreg")) => {
            Reason::QuotaExceeded
        }
        (429, _, _) | (_, _, Some("rateLimitExceeded" | "userRateLimitExceeded")) => {
            Reason::RateLimited
        }
        (403, _, _) => Reason::AccessDenied,
        (404, _, _) => Reason::NotFound,
        (410, _, _) => Reason::Deleted,
        (408 | 504, _, _) => Reason::Timeout,
        (500..=599, _, _) => Reason::ProviderUnavailable,
        _ => Reason::ProviderError,
    }
}
