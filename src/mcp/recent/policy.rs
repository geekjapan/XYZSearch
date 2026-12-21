// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
use reqwest::header::HeaderValue;

pub(super) const SEARCH_LIMIT: usize = 10;
pub(super) const TIMEOUT_SECONDS: u64 = 8;
const RESEARCH_TOOLS: [&str; 5] = [
    "research_sources",
    "compare_sources",
    "get_timeline",
    "get_trends",
    "verify_claim",
];

#[derive(Serialize, JsonSchema)]
pub(in crate::mcp) struct Discovery {
    general_search: bool,
    domain_search: bool,
    external: bool,
    social_evidence: &'static str,
}

#[derive(Serialize, JsonSchema)]
pub(in crate::mcp) struct Capability {
    configured: bool,
    available: bool,
    reason: Option<Reason>,
    max_search_days: u32,
    lookup_limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment_limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment_depth: Option<usize>,
    page_limit: usize,
    max_pages: usize,
    result_limit: usize,
    timeout_seconds: u64,
    usage: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    ToolDenied,
    ExternalDisabled,
    AccessDenied,
    MissingCredentials,
    InvalidUserAgent,
    ApprovalRequired,
    NotConfigured,
    EngineUnavailable,
    NoDatedEvidence,
    RecentWindowOnly,
    ProviderUnavailable,
    ProviderError,
    AuthenticationFailed,
    RateLimited,
    QuotaExceeded,
    Timeout,
    NotFound,
    Private,
    Deleted,
    InvalidResponse,
    ResponseTooLarge,
}

#[derive(Clone)]
pub(super) struct Credentials {
    pub(super) token: HeaderValue,
    pub(super) user_agent: HeaderValue,
}

#[derive(Clone)]
struct Policy {
    credentials: Result<Credentials, Reason>,
    approved: bool,
    permitted: bool,
}

#[derive(Clone)]
pub(in crate::mcp) struct Providers {
    policies: BTreeMap<Provider, Policy>,
    #[cfg(test)]
    pub(super) origin: Option<String>,
}

impl Provider {
    pub(super) fn usage(self) -> &'static str {
        match self {
            Self::X => "pay_per_use",
            Self::Reddit => "prior_approval_oauth",
            Self::Youtube => "search_list_quota",
        }
    }

    pub(super) fn max_search_days(self) -> u32 {
        if self == Self::X { 7 } else { 365 }
    }
}

impl Providers {
    pub(in crate::mcp) fn read(get: impl Fn(&str) -> Option<String>) -> Self {
        let policies = [
            (Provider::X, "XYZ_X_BEARER_TOKEN", "XYZ_ALLOW_X"),
            (Provider::Reddit, "XYZ_REDDIT_TOKEN", "XYZ_ALLOW_REDDIT"),
            (
                Provider::Youtube,
                "XYZ_YOUTUBE_API_KEY",
                "XYZ_ALLOW_YOUTUBE",
            ),
        ]
        .into_iter()
        .map(|(provider, key, flag)| {
            let credentials = get(key)
                .filter(|s| !s.trim().is_empty())
                .ok_or(Reason::MissingCredentials)
                .and_then(|raw| {
                    let header = if provider == Provider::Youtube {
                        raw
                    } else {
                        format!("Bearer {raw}")
                    };
                    let mut token =
                        HeaderValue::from_str(&header).map_err(|_| Reason::MissingCredentials)?;
                    token.set_sensitive(true);
                    let user_agent = if provider == Provider::Reddit {
                        let ua = get("XYZ_REDDIT_USER_AGENT").ok_or(Reason::InvalidUserAgent)?;
                        if !REDDIT_USER_AGENT.is_match(&ua) {
                            return Err(Reason::InvalidUserAgent);
                        }
                        HeaderValue::from_str(&ua).map_err(|_| Reason::InvalidUserAgent)?
                    } else {
                        HeaderValue::from_static(concat!("XYZSearch/", env!("CARGO_PKG_VERSION")))
                    };
                    Ok(Credentials { token, user_agent })
                });
            (
                provider,
                Policy {
                    credentials,
                    approved: get(flag).as_deref() == Some("1"),
                    permitted: true,
                },
            )
        })
        .collect();
        Self {
            policies,
            #[cfg(test)]
            origin: None,
        }
    }

    pub(in crate::mcp) fn restrict(&mut self, allowed: &[Provider]) {
        for (provider, policy) in &mut self.policies {
            policy.permitted &= allowed.contains(provider);
        }
    }
}

static REDDIT_USER_AGENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^[^:\s]+:[^:\s]+:[^:\s]+ \(by /u/[a-zA-Z0-9_-]+\)$").unwrap()
});

impl McpServer {
    pub(in crate::mcp) fn discovery(&self) -> Discovery {
        let search = self.tool_router.has_route("search");
        Discovery {
            general_search: search,
            domain_search: search,
            external: search && !self.searcher.is_local_only(),
            social_evidence: "url_only",
        }
    }

    pub(super) fn provider_access(&self, provider: Provider) -> Result<&Credentials, Reason> {
        if !RESEARCH_TOOLS
            .iter()
            .any(|name| self.tool_router.has_route(name))
        {
            return Err(Reason::ToolDenied);
        }
        if self.searcher.is_local_only() {
            return Err(Reason::ExternalDisabled);
        }
        let policy = &self.providers.policies[&provider];
        if !policy.permitted {
            return Err(Reason::AccessDenied);
        }
        let credentials = policy.credentials.as_ref().map_err(|reason| *reason)?;
        if !policy.approved {
            return Err(Reason::ApprovalRequired);
        }
        Ok(credentials)
    }

    pub(in crate::mcp) fn provider_capabilities(&self) -> BTreeMap<Provider, Capability> {
        self.providers
            .policies
            .iter()
            .map(|(&provider, policy)| {
                let reason = self.provider_access(provider).err();
                (
                    provider,
                    Capability {
                        configured: policy.credentials.is_ok(),
                        available: reason.is_none(),
                        reason,
                        max_search_days: provider.max_search_days(),
                        lookup_limit: usize::from(provider != Provider::Youtube),
                        comment_limit: (provider == Provider::Reddit)
                            .then_some(reddit::COMMENT_LIMIT),
                        comment_depth: (provider == Provider::Reddit)
                            .then_some(reddit::COMMENT_DEPTH),
                        page_limit: 1,
                        max_pages: if provider == Provider::Reddit {
                            reddit::MAX_PAGES
                        } else {
                            1
                        },
                        result_limit: SEARCH_LIMIT,
                        timeout_seconds: TIMEOUT_SECONDS,
                        usage: provider.usage(),
                    },
                )
            })
            .collect()
    }
}
